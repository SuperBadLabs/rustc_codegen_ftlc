use crate::abi::{self, ArgAbiKind, LoweredFnAbi, RetAbi};
use ftlc_sys::{BinOp, DebugInfoMeta, FtlcApi, FtlcBlock, FtlcFn, FtlcInst, Module as FtlcModule, OvfKind, Ty as FtlcTy, UnOp};
use rustc_abi::{BackendRepr, FieldIdx, TagEncoding, Variants};
use rustc_attr_ir::lang_items::LangItem;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::interpret::{AllocId, Scalar as MirScalar};
use rustc_middle::mir::{
    self, AggregateKind, AssertKind, BasicBlock, BinOp as MirBinOp, CastKind, Const, ConstOperand,
    ConstValue, Local, Operand, Place, PlaceElem, Rvalue, StatementKind, TerminatorKind,
    UnOp as MirUnOp, UnwindAction, UnwindTerminateReason,
};
use rustc_middle::ty::adjustment::PointerCoercion;
use rustc_middle::ty::layout::{HasTyCtxt, HasTypingEnv, TyAndLayout};
use rustc_middle::ty::{self, Instance, InstanceKind, Ty, TyCtxt, TypingEnv};
use rustc_span::{Span, Spanned, DUMMY_SP};
use std::collections::HashMap;

pub struct DebugMetaBuilder {
    pub meta: DebugInfoMeta,
    dir_map: HashMap<String, u32>,
    file_map: HashMap<(u32, String), u32>,
    loc_map: HashMap<(u32, u32, u16), u32>,
}

impl DebugMetaBuilder {
    pub fn new(tcx: TyCtxt<'_>) -> Self {
        let comp_dir = tcx
            .sess
            .opts
            .working_dir
            .path(rustc_span::RemapPathScopeComponents::DEBUGINFO)
            .to_string_lossy()
            .into_owned();
        let cu_name = tcx
            .sess
            .io
            .input
            .opt_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE).to_string());
        Self {
            meta: DebugInfoMeta {
                producer: "rustc_codegen_ftlc v0.4.0".to_string(),
                comp_dir,
                cu_name,
                dirs: Vec::new(),
                files: Vec::new(),
                locs: Vec::new(),
            },
            dir_map: HashMap::new(),
            file_map: HashMap::new(),
            loc_map: HashMap::new(),
        }
    }

    pub fn intern_span(&mut self, tcx: TyCtxt<'_>, span: Span) -> u32 {
        if span.is_dummy() {
            return 0;
        }
        let sp = if span.from_expansion() {
            let cs = span.source_callsite();
            if cs.is_dummy() { span } else { cs }
        } else {
            span
        };
        let sm = tcx.sess.source_map();
        let loc = sm.lookup_char_pos(sp.lo());
        let line = loc.line as u32;
        if line == 0 {
            return 0;
        }
        let col = (loc.col_display.saturating_add(1)).min(u16::MAX as usize) as u16;
        let path_str = loc.file.name.prefer_remapped_unconditionally().to_string();
        if path_str.is_empty() || path_str.starts_with('<') {
            return 0;
        }
        let p = std::path::Path::new(&path_str);
        let dir_str = p
            .parent()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file_str = p
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());
        let dir_idx = if dir_str.is_empty() {
            0u32
        } else if let Some(&id) = self.dir_map.get(&dir_str) {
            id
        } else {
            self.meta.dirs.push(dir_str.clone());
            let id = self.meta.dirs.len() as u32;
            self.dir_map.insert(dir_str, id);
            id
        };
        let fkey = (dir_idx, file_str);
        let file_idx = if let Some(&id) = self.file_map.get(&fkey) {
            id
        } else {
            self.meta.files.push(fkey.clone());
            let id = self.meta.files.len() as u32;
            self.file_map.insert(fkey, id);
            id
        };
        let lkey = (file_idx, line, col);
        if let Some(&id) = self.loc_map.get(&lkey) {
            id
        } else {
            self.meta.locs.push(lkey);
            let id = self.meta.locs.len() as u32;
            self.loc_map.insert(lkey, id);
            id
        }
    }
}

pub(crate) fn ty_is_signed(ty: Ty<'_>) -> bool {
    matches!(ty.kind(), ty::Int(_))
}

pub struct CodegenCx<'tcx> {
    pub tcx: TyCtxt<'tcx>,
    pub ftlc: FtlcModule,
    pub fn_map: HashMap<Instance<'tcx>, *mut FtlcFn>,
    pub fn_by_name: HashMap<String, *mut FtlcFn>,
    pub static_globals: HashMap<DefId, i32>,
    pub local_statics: HashMap<DefId, bool>,
    pub alloc_globals: HashMap<AllocId, i32>,
    pub abort_fn: Option<*mut FtlcFn>,
    pub unwind_resume_fn: Option<*mut FtlcFn>,
    pub defined_instances: std::collections::HashSet<Instance<'tcx>>,
    pub has_avx2: bool,
    pub is_aarch64: bool,
    pub is_macos: bool,
    pub has_neon: bool,
    pub has_a64_crc: bool,
    pub has_a64_pmull: bool,
    pub emit_debug_lines: bool,
    pub unwind_enabled: bool,
    pub debug_meta: Option<DebugMetaBuilder>,
}

impl<'tcx> CodegenCx<'tcx> {
    pub fn new(tcx: TyCtxt<'tcx>, emit_debug_lines: bool, unwind_enabled: bool) -> Self {
        let ftlc = FtlcModule::new();
        Self {
            tcx,
            ftlc,
            fn_map: HashMap::new(),
            fn_by_name: HashMap::new(),
            static_globals: HashMap::new(),
            local_statics: HashMap::new(),
            alloc_globals: HashMap::new(),
            abort_fn: None,
            unwind_resume_fn: None,
            defined_instances: std::collections::HashSet::new(),
            has_avx2: false,
            is_aarch64: false,
            is_macos: false,
            has_neon: false,
            has_a64_crc: false,
            has_a64_pmull: false,
            emit_debug_lines,
            unwind_enabled,
            debug_meta: if emit_debug_lines { Some(DebugMetaBuilder::new(tcx)) } else { None },
        }
    }

    pub fn take_debug_meta(&mut self) -> Option<DebugInfoMeta> {
        self.debug_meta.take().map(|b| b.meta)
    }

    pub fn intern_span(&mut self, span: Span) -> u32 {
        let tcx = self.tcx;
        match self.debug_meta.as_mut() {
            Some(b) => b.intern_span(tcx, span),
            None => 0,
        }
    }

    pub fn get_unwind_resume_fn(&mut self) -> *mut FtlcFn {
        if let Some(f) = self.unwind_resume_fn {
            return f;
        }
        let f = self.ftlc.add_func_extern("_Unwind_Resume", FtlcTy::None, &[FtlcTy::I64], false);
        self.unwind_resume_fn = Some(f);
        f
    }

    pub fn typing_env(&self) -> TypingEnv<'tcx> {
        TypingEnv::fully_monomorphized()
    }

    pub fn layout_of(&self, ty: Ty<'tcx>) -> TyAndLayout<'tcx> {
        self.tcx
            .layout_of(self.typing_env().as_query_input(ty))
            .expect("layout_of failed")
    }

    pub fn fn_abi_of_instance_with_extra(
        &self,
        instance: Instance<'tcx>,
        extra_args: &'tcx ty::List<Ty<'tcx>>,
    ) -> LoweredFnAbi {
        let fn_abi = self
            .tcx
            .fn_abi_of_instance(self.typing_env().as_query_input((instance, extra_args)))
            .expect("fn_abi_of_instance failed");
        abi::lower_fn_abi(&self.tcx.data_layout, fn_abi, self.is_aarch64, self.is_macos)
    }

    pub fn fn_abi_of_instance(&self, instance: Instance<'tcx>) -> LoweredFnAbi {
        self.fn_abi_of_instance_with_extra(instance, ty::List::empty())
    }

    pub fn fn_abi_of_fn_ptr_with_extra(
        &self,
        sig: ty::PolyFnSig<'tcx>,
        extra_args: &'tcx ty::List<Ty<'tcx>>,
    ) -> LoweredFnAbi {
        let fn_abi = self
            .tcx
            .fn_abi_of_fn_ptr(self.typing_env().as_query_input((sig, extra_args)))
            .expect("fn_abi_of_fn_ptr failed");
        abi::lower_fn_abi(&self.tcx.data_layout, fn_abi, self.is_aarch64, self.is_macos)
    }

    pub fn get_abort_fn(&mut self) -> *mut FtlcFn {
        if let Some(f) = self.abort_fn {
            return f;
        }
        let f = self.get_or_declare_extern_c("abort", FtlcTy::None, &[]);
        self.abort_fn = Some(f);
        f
    }

    pub fn get_or_declare_extern_c(&mut self, name: &str, ret: FtlcTy, params: &[FtlcTy]) -> *mut FtlcFn {
        if let Some(&f) = self.fn_by_name.get(name) {
            return f;
        }
        // Unknown C signature: mark variadic-safe (is_extern=2 -> sets %eax = fi before call).
        let f = self.ftlc.add_func_extern(name, ret, params, true);
        self.fn_by_name.insert(name.to_string(), f);
        f
    }

    fn apply_fn_attrs(&self, instance: Instance<'tcx>, f: *mut FtlcFn, set_inline: bool) {
        let mut always = 0i32;
        let mut flags = 0i32;
        if let InstanceKind::Item(def_id) = instance.def {
            let cfa = self.tcx.codegen_fn_attrs(def_id);
            if set_inline {
                if matches!(
                    cfa.inline,
                    rustc_attr_ir::InlineAttr::Always | rustc_attr_ir::InlineAttr::Force { .. }
                ) {
                    always = 1;
                } else if matches!(cfa.inline, rustc_attr_ir::InlineAttr::Hint) {
                    always = 2;
                } else if matches!(cfa.inline, rustc_attr_ir::InlineAttr::Never) {
                    flags |= 1;
                }
            }
            if cfa.flags.contains(rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::COLD) {
                flags |= 2;
            }
        }
        let inst_ty = instance.ty(self.tcx, self.typing_env());
        let is_never = match inst_ty.kind() {
            ty::FnDef(..) | ty::FnPtr(..) => inst_ty.fn_sig(self.tcx).output().skip_binder().is_never(),
            ty::Closure(_, args) => args.as_closure().sig().output().skip_binder().is_never(),
            _ => false,
        };
        if is_never {
            flags |= 6; // Cold + NoReturn
        }
        if always != 0 || flags != 0 {
            unsafe { (self.ftlc.api().func_set_inline_hint)(f, always, flags) };
        }
    }

    pub fn declare_defined_fn(&mut self, instance: Instance<'tcx>, export_kind: i32) -> *mut FtlcFn {
        if let Some(&f) = self.fn_map.get(&instance) {
            return f;
        }
        let raw_sym = self.tcx.symbol_name(instance).name;
        let sym = raw_sym.strip_prefix('\x01').unwrap_or(raw_sym).to_string();
        let lowered = self.fn_abi_of_instance(instance);
        let inst_ty = instance.ty(self.tcx, self.typing_env());
        let is_variadic = match inst_ty.kind() {
            ty::FnDef(..) | ty::FnPtr(..) => inst_ty.fn_sig(self.tcx).c_variadic(),
            _ => false,
        };
        let f = self
            .ftlc
            .add_func_def_variadic(&sym, lowered.ret_ftlc_ty, &lowered.ftlc_params, export_kind, is_variadic);
        if lowered.has_sret && lowered.sret_size > 0 {
            self.ftlc.func_set_sret_size(f, lowered.sret_size);
        }
        if lowered.sret_in_x8 {
            self.ftlc.func_set_a64_sret(f);
        }
        for (idx, pa) in lowered.param_attrs.iter().enumerate() {
            if pa.noalias || pa.deref_bytes > 0 || pa.nonnull || pa.on_stack {
                self.ftlc.func_set_param_attrs(f, idx as i32, pa.noalias, pa.deref_bytes, pa.nonnull, pa.on_stack);
            }
            if pa.align_even {
                self.ftlc.func_set_param_align_even(f, idx as i32);
            }
        }
        if let InstanceKind::Item(def_id) = instance.def {
            let cfa = self.tcx.codegen_fn_attrs(def_id);
            let link_section = cfa.link_section.map(|s| s.as_str().to_string());
            let is_used = cfa.flags.intersects(
                rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::USED_COMPILER
                    | rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::USED_LINKER,
            );
            if link_section.is_some() || is_used {
                self.ftlc.func_set_link_section(f, link_section.as_deref(), is_used);
            }
        }
        self.apply_fn_attrs(instance, f, true);
        self.fn_map.insert(instance, f);
        self.fn_by_name.insert(sym, f);
        self.defined_instances.insert(instance);
        f
    }

    pub fn get_or_declare_fn(&mut self, instance: Instance<'tcx>) -> *mut FtlcFn {
        if let Some(&f) = self.fn_map.get(&instance) {
            return f;
        }
        let raw_sym = self.tcx.symbol_name(instance).name;
        let sym = raw_sym.strip_prefix('\x01').unwrap_or(raw_sym).to_string();
        if let Some(&f) = self.fn_by_name.get(&sym) {
            self.fn_map.insert(instance, f);
            return f;
        }
        let inst_ty = instance.ty(self.tcx, self.typing_env());
        let is_variadic = match inst_ty.kind() {
            ty::FnDef(..) | ty::FnPtr(..) => inst_ty.fn_sig(self.tcx).c_variadic(),
            _ => false,
        };
        let lowered = self.fn_abi_of_instance(instance);
        let f = self
            .ftlc
            .add_func_extern(&sym, lowered.ret_ftlc_ty, &lowered.ftlc_params, is_variadic);
        if lowered.sret_in_x8 {
            self.ftlc.func_set_a64_sret(f);
        }
        for (idx, pa) in lowered.param_attrs.iter().enumerate() {
            if pa.on_stack {
                self.ftlc.func_set_param_attrs(f, idx as i32, false, 0, false, true);
            }
            if pa.align_even {
                self.ftlc.func_set_param_align_even(f, idx as i32);
            }
        }
        self.apply_fn_attrs(instance, f, false);
        self.fn_map.insert(instance, f);
        self.fn_by_name.insert(sym, f);
        f
    }

    pub fn codegen_fn(&mut self, instance: Instance<'tcx>) {
        let mir = self.tcx.instance_mir(instance.def);
        let ftlc_fn = self.fn_map[&instance];
        let fn_abi = self.fn_abi_of_instance(instance);

        let api = self.ftlc.api();
        let entry_block = unsafe { (api.func_add_block)(ftlc_fn) };
        if self.emit_debug_lines {
            let decl_loc = self.intern_span(mir.span);
            if decl_loc != 0 {
                unsafe { (api.func_set_decl_loc)(ftlc_fn, decl_loc) };
            }
        }

        let reachable = self.compute_reachable_bbs(instance, mir);
        let mut bb_map: Vec<*mut FtlcBlock> = Vec::with_capacity(mir.basic_blocks.len());
        for &is_reach in &reachable {
            if is_reach {
                bb_map.push(unsafe { (api.func_add_block)(ftlc_fn) });
            } else {
                bb_map.push(std::ptr::null_mut());
            }
        }

        let mut fx = FnCx {
            cx: self,
            instance,
            mir,
            ftlc_fn,
            fn_abi,
            api,
            bb_map,
            cur_bb: entry_block,
            local_slots: Vec::with_capacity(mir.local_decls.len()),
            local_layouts: Vec::with_capacity(mir.local_decls.len()),
            sret_ptr: None,
            caller_location: None,
            shared_trap_bb: None,
            exc_ptr_slot: None,
            cleanup_lp_cache: HashMap::new(),
            terminate_lp_cache: HashMap::new(),
            bb_const_simd: HashMap::new(),
            bb_splat_scalar: HashMap::new(),
            bb_fn_ptr: HashMap::new(),
            fn_const_int: HashMap::new(),
            cur_bb_stmts: std::ptr::null(),
            cur_bb_stmts_len: 0,
            cur_bb_stmt_idx: 0,
        };

        fx.lower_function();
        unsafe { (api.func_set_cur_loc)(ftlc_fn, 0) };
    }

    pub(crate) fn is_elided_overflow_assert(&self, msg: &mir::AssertMessage<'tcx>) -> bool {
        if self.tcx.sess.overflow_checks() {
            return false;
        }
        matches!(
            msg,
            mir::AssertKind::Overflow(
                MirBinOp::Add | MirBinOp::Sub | MirBinOp::Mul | MirBinOp::Shl | MirBinOp::Shr,
                _,
                _,
            ) | mir::AssertKind::OverflowNeg(_)
        )
    }

    pub(crate) fn eval_const_int_operand(&self, instance: Instance<'tcx>, op: &Operand<'tcx>) -> Option<u128> {
        match op {
            Operand::Constant(cbox) => {
                let c = instance.instantiate_mir_and_normalize_erasing_regions(
                    self.tcx,
                    self.typing_env(),
                    ty::EarlyBinder::bind(self.tcx, cbox.const_),
                );
                let cv = match c {
                    Const::Val(cv, _) => cv,
                    Const::Unevaluated(uv, _) => {
                        self.tcx.const_eval_resolve(self.typing_env(), uv, rustc_span::DUMMY_SP).ok()?
                    }
                    Const::Ty(_, ct) => self.tcx.valtree_to_const_val(ct.try_to_value()?),
                };
                match cv {
                    ConstValue::Scalar(MirScalar::Int(si)) => Some(si.to_bits(si.size())),
                    _ => None,
                }
            }
            Operand::RuntimeChecks(checks) => Some(u128::from(checks.value(self.tcx.sess))),
            _ => None,
        }
    }

    pub(crate) fn is_trivial_cleanup_bb(
        &self,
        instance: Instance<'tcx>,
        mir: &'tcx mir::Body<'tcx>,
        start: BasicBlock,
    ) -> bool {
        fn op_is_non_indirect<'tcx>(op: &Operand<'tcx>) -> bool {
            match op {
                Operand::Constant(_) | Operand::RuntimeChecks(_) => true,
                Operand::Copy(p) | Operand::Move(p) => !p.is_indirect(),
            }
        }
        fn dfs<'tcx>(
            cx: &CodegenCx<'tcx>,
            instance: Instance<'tcx>,
            mir: &'tcx mir::Body<'tcx>,
            bb: BasicBlock,
            visited: &mut [u8],
            count: &mut usize,
        ) -> bool {
            let idx = bb.as_usize();
            match visited[idx] {
                2 => return true,
                1 => return false, // cycle
                _ => {}
            }
            if *count >= 64 {
                return false;
            }
            *count += 1;
            visited[idx] = 1;

            let bb_data = &mir.basic_blocks[bb];
            for stmt in &bb_data.statements {
                match &stmt.kind {
                    StatementKind::StorageLive(_)
                    | StatementKind::StorageDead(_)
                    | StatementKind::StorageAlloc(_)
                    | StatementKind::Nop
                    | StatementKind::FakeRead(_)
                    | StatementKind::AscribeUserType(..)
                    | StatementKind::Coverage(_)
                    | StatementKind::ConstEvalCounter
                    | StatementKind::PlaceMention(_)
                    | StatementKind::BackwardIncompatibleDropHint { .. } => {}
                    StatementKind::SetDiscriminant { place, .. } => {
                        if place.is_indirect() {
                            return false;
                        }
                    }
                    StatementKind::Assign(assign) => {
                        let (place, rvalue) = assign.as_ref();
                        if place.is_indirect() {
                            return false;
                        }
                        let ok = match rvalue {
                            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => op_is_non_indirect(op),
                            Rvalue::Discriminant(p) => !p.is_indirect(),
                            _ => false,
                        };
                        if !ok {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }

            let trivial = match &bb_data.terminator.kind {
                TerminatorKind::UnwindResume | TerminatorKind::Unreachable => true,
                TerminatorKind::Goto { target, .. }
                | TerminatorKind::FalseUnwind { real_target: target, .. } => {
                    dfs(cx, instance, mir, *target, visited, count)
                }
                TerminatorKind::SwitchInt { discr, targets } => {
                    if !op_is_non_indirect(discr) {
                        false
                    } else if let Some(val) = cx.eval_const_int_operand(instance, discr) {
                        dfs(cx, instance, mir, targets.target_for_value(val), visited, count)
                    } else {
                        targets
                            .all_targets()
                            .iter()
                            .all(|&t| dfs(cx, instance, mir, t, visited, count))
                    }
                }
                TerminatorKind::Drop { place, target, .. } => {
                    let raw_ty = place.ty(mir, cx.tcx).ty;
                    let ty = instance.instantiate_mir_and_normalize_erasing_regions(
                        cx.tcx,
                        cx.typing_env(),
                        ty::EarlyBinder::bind(cx.tcx, raw_ty),
                    );
                    let drop_inst = Instance::resolve_drop_glue(cx.tcx, ty);
                    if matches!(drop_inst.def, InstanceKind::Shim(ty::ShimKind::DropGlue(_, None))) {
                        dfs(cx, instance, mir, *target, visited, count)
                    } else {
                        false
                    }
                }
                TerminatorKind::Call { func, target: Some(t), .. } => {
                    let raw_fty = func.ty(mir, cx.tcx);
                    let fty = instance.instantiate_mir_and_normalize_erasing_regions(
                        cx.tcx,
                        cx.typing_env(),
                        ty::EarlyBinder::bind(cx.tcx, raw_fty),
                    );
                    if let ty::FnDef(def_id, substs) = fty.kind() {
                        let inst = Instance::expect_resolve(
                            cx.tcx,
                            cx.typing_env(),
                            def_id,
                            substs.skip_binder(),
                            DUMMY_SP,
                        );
                        if matches!(inst.def, InstanceKind::Shim(ty::ShimKind::DropGlue(_, None))) {
                            dfs(cx, instance, mir, *t, visited, count)
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if trivial {
                visited[idx] = 2;
            }
            trivial
        }

        let mut visited = vec![0u8; mir.basic_blocks.len()];
        let mut count = 0usize;
        dfs(self, instance, mir, start, &mut visited, &mut count)
    }

    fn compute_reachable_bbs(&self, instance: Instance<'tcx>, mir: &'tcx mir::Body<'tcx>) -> Vec<bool> {
        let n = mir.basic_blocks.len();
        let mut reachable = vec![false; n];
        if n == 0 {
            return reachable;
        }
        let mut stack = vec![mir::START_BLOCK];
        reachable[mir::START_BLOCK.as_usize()] = true;
        while let Some(bb) = stack.pop() {
            let term = &mir.basic_blocks[bb].terminator;
            match &term.kind {
                TerminatorKind::SwitchInt { discr, targets } => {
                    if let Some(val) = self.eval_const_int_operand(instance, discr) {
                        let t = targets.target_for_value(val);
                        if !reachable[t.as_usize()] {
                            reachable[t.as_usize()] = true;
                            stack.push(t);
                        }
                    } else {
                        for t in targets.all_targets() {
                            if !reachable[t.as_usize()] {
                                reachable[t.as_usize()] = true;
                                stack.push(*t);
                            }
                        }
                    }
                }
                TerminatorKind::Assert { cond, expected, target, unwind, .. } => {
                    if !reachable[target.as_usize()] {
                        reachable[target.as_usize()] = true;
                        stack.push(*target);
                    }
                    if self.unwind_enabled {
                        if let UnwindAction::Cleanup(cbb) = *unwind {
                            if !self.is_trivial_cleanup_bb(instance, mir, cbb) && !reachable[cbb.as_usize()] {
                                reachable[cbb.as_usize()] = true;
                                stack.push(cbb);
                            }
                        }
                    }
                    let _ = (cond, expected);
                }
                TerminatorKind::Call { target, unwind, .. } => {
                    if let Some(t) = *target {
                        if !reachable[t.as_usize()] {
                            reachable[t.as_usize()] = true;
                            stack.push(t);
                        }
                    }
                    if self.unwind_enabled {
                        if let UnwindAction::Cleanup(cbb) = *unwind {
                            if !self.is_trivial_cleanup_bb(instance, mir, cbb) && !reachable[cbb.as_usize()] {
                                reachable[cbb.as_usize()] = true;
                                stack.push(cbb);
                            }
                        }
                    }
                }
                TerminatorKind::Drop { target, unwind, .. } => {
                    if !reachable[target.as_usize()] {
                        reachable[target.as_usize()] = true;
                        stack.push(*target);
                    }
                    if self.unwind_enabled {
                        if let UnwindAction::Cleanup(cbb) = *unwind {
                            if !self.is_trivial_cleanup_bb(instance, mir, cbb) && !reachable[cbb.as_usize()] {
                                reachable[cbb.as_usize()] = true;
                                stack.push(cbb);
                            }
                        }
                    }
                }
                _ => {
                    for t in term.successors() {
                        if !reachable[t.as_usize()] {
                            reachable[t.as_usize()] = true;
                            stack.push(t);
                        }
                    }
                }
            }
        }
        reachable
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) enum Val {
    Zst,
    Scalar(*mut FtlcInst, FtlcTy),
    Pair(*mut FtlcInst, FtlcTy, *mut FtlcInst, FtlcTy),
    ByRef(*mut FtlcInst),
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct PlaceRef<'tcx> {
    pub(crate) ptr: *mut FtlcInst,
    pub(crate) extra: Option<*mut FtlcInst>,
    pub(crate) layout: TyAndLayout<'tcx>,
}

pub(crate) struct FnCx<'a, 'tcx> {
    pub(crate) cx: &'a mut CodegenCx<'tcx>,
    pub(crate) instance: Instance<'tcx>,
    pub(crate) mir: &'tcx mir::Body<'tcx>,
    pub(crate) ftlc_fn: *mut FtlcFn,
    pub(crate) fn_abi: LoweredFnAbi,
    pub(crate) api: &'static FtlcApi,
    pub(crate) bb_map: Vec<*mut FtlcBlock>,
    pub(crate) cur_bb: *mut FtlcBlock,
    pub(crate) local_slots: Vec<Option<*mut FtlcInst>>,
    pub(crate) local_layouts: Vec<TyAndLayout<'tcx>>,
    pub(crate) sret_ptr: Option<*mut FtlcInst>,
    pub(crate) caller_location: Option<*mut FtlcInst>,
    pub(crate) shared_trap_bb: Option<*mut FtlcBlock>,
    pub(crate) exc_ptr_slot: Option<*mut FtlcInst>,
    pub(crate) cleanup_lp_cache: HashMap<BasicBlock, *mut FtlcBlock>,
    pub(crate) terminate_lp_cache: HashMap<u8, *mut FtlcBlock>,
    pub(crate) bb_const_simd: HashMap<Local, Vec<u64>>,
    pub(crate) bb_splat_scalar: HashMap<Local, (*mut FtlcInst, FtlcTy)>,
    pub(crate) bb_fn_ptr: HashMap<Local, *mut FtlcFn>,
    pub(crate) fn_const_int: HashMap<Local, u128>,
    pub(crate) cur_bb_stmts: *const mir::Statement<'tcx>,
    pub(crate) cur_bb_stmts_len: usize,
    pub(crate) cur_bb_stmt_idx: usize,
}

impl<'a, 'tcx> FnCx<'a, 'tcx> {
    pub(crate) fn monomorphize<T: ty::TypeFoldable<TyCtxt<'tcx>> + Copy>(&self, value: T) -> T {
        self.instance.instantiate_mir_and_normalize_erasing_regions(
            self.cx.tcx,
            self.cx.typing_env(),
            ty::EarlyBinder::bind(self.cx.tcx, value),
        )
    }

    pub(crate) fn eval_const_int(&self, op: &Operand<'tcx>) -> Option<u128> {
        if let Some(v) = self.cx.eval_const_int_operand(self.instance, op) {
            return Some(v);
        }
        if let Operand::Copy(p) | Operand::Move(p) = op {
            if p.projection.is_empty() {
                return self.fn_const_int.get(&p.local).copied();
            }
        }
        None
    }

    pub(crate) fn emit_const(&self, ty: FtlcTy, val: i64) -> *mut FtlcInst {
        unsafe { (self.api.emit_const)(self.ftlc_fn, self.cur_bb, ty as u8, val) }
    }

    pub(crate) fn emit_fconst(&self, ty: FtlcTy, val: f64) -> *mut FtlcInst {
        unsafe { (self.api.emit_fconst)(self.ftlc_fn, self.cur_bb, ty as u8, val) }
    }

    pub(crate) fn emit_binop(&self, op: BinOp, ty: FtlcTy, l: *mut FtlcInst, r: *mut FtlcInst) -> *mut FtlcInst {
        unsafe { (self.api.emit_binop)(self.ftlc_fn, self.cur_bb, op as u8, ty as u8, l, r) }
    }

    pub(crate) fn emit_unop(&self, op: UnOp, ty: FtlcTy, x: *mut FtlcInst) -> *mut FtlcInst {
        unsafe { (self.api.emit_unop)(self.ftlc_fn, self.cur_bb, op as u8, ty as u8, x) }
    }

    pub(crate) fn emit_load(&self, ty: FtlcTy, mem_ty: FtlcTy, signed: bool, ptr: *mut FtlcInst, align: u32) -> *mut FtlcInst {
        unsafe {
            (self.api.emit_load)(
                self.ftlc_fn,
                self.cur_bb,
                ty as u8,
                mem_ty as u8,
                signed as i32,
                ptr,
                align.max(1),
            )
        }
    }

    pub(crate) fn emit_store(&self, mem_ty: FtlcTy, ptr: *mut FtlcInst, val: *mut FtlcInst, align: u32) {
        unsafe {
            (self.api.emit_store)(self.ftlc_fn, self.cur_bb, mem_ty as u8, ptr, val, align.max(1))
        }
    }

    pub(crate) fn emit_memcopy(&self, dst: *mut FtlcInst, src: *mut FtlcInst, nbytes: i64, align: u32) {
        // FTLC's ir/memory.cpp maps MemCopy align==64 -> Ty::V512 (AVX-512 vmovdqu64),
        // align==32 -> Ty::V256 (AVX), and align>=128 -> broken stride. Clamp to target ISA.
        let max_align = if self.cx.has_avx2 { 32 } else { 16 };
        let clamped = align.min(max_align);
        unsafe {
            (self.api.emit_memcopy)(self.ftlc_fn, self.cur_bb, dst, src, nbytes, clamped)
        }
    }

    pub(crate) fn emit_ptr_add(&self, ptr: *mut FtlcInst, byte_off: i64) -> *mut FtlcInst {
        if byte_off == 0 {
            return ptr;
        }
        let c = self.emit_const(FtlcTy::I64, byte_off);
        self.emit_binop(BinOp::Add, FtlcTy::I64, ptr, c)
    }

    pub(crate) fn emit_checked_int_binop(
        &self,
        arith_op: BinOp,
        ovf_kind: OvfKind,
        lt: FtlcTy,
        signed: bool,
        li: *mut FtlcInst,
        ri: *mut FtlcInst,
    ) -> (*mut FtlcInst, *mut FtlcInst) {
        if matches!(lt, FtlcTy::I8 | FtlcTy::I16 | FtlcTy::I32) {
            let wide = if lt == FtlcTy::I32 || (matches!(arith_op, BinOp::Mul) && lt == FtlcTy::I16) {
                FtlcTy::I64
            } else {
                FtlcTy::I32
            };
            let lw = self.coerce_int(li, lt, wide, signed);
            let rw = self.coerce_int(ri, lt, wide, signed);
            let res_w = self.emit_binop(arith_op, wide, lw, rw);
            let res = self.coerce_int(res_w, wide, lt, false);
            let roundtrip = self.coerce_int(res, lt, wide, signed);
            let ovf = self.emit_binop(BinOp::Ne, FtlcTy::I32, res_w, roundtrip);
            (res, ovf)
        } else if ovf_kind == OvfKind::MulUnsigned {
            let res = self.emit_binop(BinOp::Mul, lt, li, ri);
            let hi = self.emit_binop(BinOp::MulHU, lt, li, ri);
            let zero = self.emit_const(lt, 0);
            let ovf = self.emit_binop(BinOp::Ne, FtlcTy::I32, hi, zero);
            (res, ovf)
        } else {
            let res = self.emit_binop(arith_op, lt, li, ri);
            let ovf = unsafe { (self.api.emit_ovf)(self.ftlc_fn, self.cur_bb, ovf_kind as u8, li, ri) };
            (res, ovf)
        }
    }

    pub(crate) fn coerce_int(&self, val: *mut FtlcInst, from: FtlcTy, to: FtlcTy, signed: bool) -> *mut FtlcInst {
        if from == to {
            return val;
        }
        let from_sz = ty_byte_size(from);
        let to_sz = ty_byte_size(to);
        if to_sz < from_sz {
            self.emit_unop(UnOp::Trunc, to, val)
        } else if to_sz > from_sz {
            self.emit_unop(if signed { UnOp::SExt } else { UnOp::ZExt }, to, val)
        } else {
            val
        }
    }

    fn lower_function(&mut self) {
        let mut param_idx: i32 = 0;
        if self.fn_abi.has_sret {
            let p = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, param_idx) };
            param_idx += 1;
            self.sret_ptr = Some(p);
        }

        for local in self.mir.local_decls.indices() {
            let ty = self.monomorphize(self.mir.local_decls[local].ty);
            let layout = self.cx.layout_of(ty);
            self.local_layouts.push(layout);
            if local == Local::from_u32(0) && self.sret_ptr.is_some() {
                self.local_slots.push(self.sret_ptr);
            } else if layout.is_zst() {
                self.local_slots.push(None);
            } else {
                let sz = layout.size.bytes().max(1) as i64;
                let align = layout.align.bytes().max(1) as u32;
                let slot = unsafe { (self.api.emit_alloca)(self.ftlc_fn, self.cur_bb, sz, align) };
                self.local_slots.push(Some(slot));
            }
        }

        // 2. Store incoming arguments into local slots 1..=mir.arg_count (handling `rust-call` spread_arg tuple!)
        let arg_kinds = self.fn_abi.args.clone();
        let mut abi_idx = 0usize;
        for arg_i in 0..self.mir.arg_count {
            let local = Local::from_usize(arg_i + 1);
            let layout = self.local_layouts[local.as_usize()];
            let slot = self.local_slots[local.as_usize()];
            if self.mir.spread_arg == Some(local) {
                // Unpack remaining abi_idx.. into fields of the tuple local
                let num_fields = layout.fields.count();
                for f_i in 0..num_fields {
                    if abi_idx >= arg_kinds.len() {
                        break;
                    }
                    let fl = layout.field(self.cx, f_i);
                    let foff = layout.fields.offset(f_i).bytes() as i64;
                    let fptr = slot.map(|p| self.emit_ptr_add(p, foff));
                    self.store_incoming_abi_arg(&arg_kinds[abi_idx], &mut param_idx, fl, fptr);
                    abi_idx += 1;
                }
            } else if abi_idx < arg_kinds.len() {
                self.store_incoming_abi_arg(&arg_kinds[abi_idx], &mut param_idx, layout, slot);
                abi_idx += 1;
            }
        }
        if self.instance.def.requires_caller_location(self.cx.tcx) && abi_idx < arg_kinds.len() {
            let loc = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, param_idx) };
            self.caller_location = Some(loc);
        }

        let bb0 = self.bb_map[0];
        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, bb0) };

        // Pre-pass: record constant scalar & SimdVector locals (including const `simd_splat` /
        // `core_arch::simd::Simd::splat` calls fed by `const BITS as u16` casts, and copy/transmute
        // chains) so loop-invariant SIMD constants (e.g. shift counts in Teddy AVX2) propagate across BBs.
        let mut assign_count = vec![0u32; self.mir.local_decls.len()];
        let mut addr_taken = vec![false; self.mir.local_decls.len()];
        let mut single_rhs: Vec<Option<&Rvalue<'tcx>>> = vec![None; self.mir.local_decls.len()];
        let mut splat_calls: Vec<(usize, &Operand<'tcx>)> = Vec::new();
        let mut non_splat_call = vec![false; self.mir.local_decls.len()];
        for (bb, bb_data) in self.mir.basic_blocks.iter_enumerated() {
            if self.bb_map[bb.as_usize()].is_null() {
                continue;
            }
            for stmt in &bb_data.statements {
                if let StatementKind::Assign(assign) = &stmt.kind {
                    let (p, rv) = assign.as_ref();
                    let l = p.local.as_usize();
                    assign_count[l] = assign_count[l].saturating_add(1);
                    if p.projection.is_empty() && assign_count[l] == 1 {
                        single_rhs[l] = Some(rv);
                    } else {
                        single_rhs[l] = None;
                    }
                    non_splat_call[l] = true;
                    if let Rvalue::Ref(_, _, rp) | Rvalue::RawPtr(_, rp) = rv {
                        addr_taken[rp.local.as_usize()] = true;
                    }
                }
            }
            if let TerminatorKind::Call { func, args, destination, .. } = &bb_data.terminator.kind {
                let l = destination.local.as_usize();
                assign_count[l] = assign_count[l].saturating_add(1);
                single_rhs[l] = None;
                let dst_l = self.local_layouts[l];
                let mut is_matched_splat = false;
                if destination.projection.is_empty()
                    && args.len() == 1
                    && matches!(dst_l.backend_repr, BackendRepr::SimdVector { .. })
                {
                    let fty = self.monomorphize(func.ty(self.mir, self.cx.tcx));
                    if let ty::FnDef(def_id, _) = fty.kind() {
                        let is_splat = if let Some(iname) = self.cx.tcx.opt_item_name(def_id) {
                            iname.as_str() == "simd_splat"
                                || (iname.as_str() == "splat"
                                    && self.cx.tcx.crate_name(def_id.krate) == rustc_span::sym::core
                                    && self.cx.tcx.def_path_debug_str(def_id).contains("::core_arch::simd::"))
                        } else {
                            false
                        };
                        if is_splat {
                            let arg_ty = self.monomorphize(args[0].node.ty(self.mir, self.cx.tcx));
                            if !arg_ty.is_bool() {
                                splat_calls.push((l, &args[0].node));
                                is_matched_splat = true;
                            }
                        }
                    }
                }
                if !is_matched_splat {
                    non_splat_call[l] = true;
                }
            }
        }
        // Resolve constant integer locals (e.g. `_tmp = const BITS as u16`)
        let mut fn_const_int: HashMap<Local, u128> = HashMap::new();
        for _ in 0..3 {
            for (idx, rv_opt) in single_rhs.iter().enumerate() {
                if assign_count[idx] != 1 || addr_taken[idx] {
                    continue;
                }
                let local = Local::from_usize(idx);
                if fn_const_int.contains_key(&local) {
                    continue;
                }
                let dst_l = self.local_layouts[idx];
                if !matches!(dst_l.backend_repr, BackendRepr::Scalar(_)) {
                    continue;
                }
                let Some(rv) = rv_opt else { continue; };
                let eval_int = |op: &Operand<'tcx>, map: &HashMap<Local, u128>| -> Option<u128> {
                    if let Some(v) = self.cx.eval_const_int_operand(self.instance, op) {
                        return Some(v);
                    }
                    if let Operand::Copy(sp) | Operand::Move(sp) = op {
                        if sp.projection.is_empty() {
                            return map.get(&sp.local).copied();
                        }
                    }
                    None
                };
                match rv {
                    Rvalue::Use(op, _) => {
                        if let Some(v) = eval_int(op, &fn_const_int) {
                            fn_const_int.insert(local, v);
                        }
                    }
                    Rvalue::Cast(CastKind::IntToInt, op, _) => {
                        if let Some(v) = eval_int(op, &fn_const_int) {
                            let bits = dst_l.size.bits();
                            let masked = if bits >= 128 { v } else { v & ((1u128 << bits) - 1) };
                            fn_const_int.insert(local, masked);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut call_const_simd: Vec<Option<Vec<u64>>> = vec![None; self.mir.local_decls.len()];
        self.fn_const_int = fn_const_int.clone();
        for (l, arg_op) in splat_calls {
            if addr_taken[l] || non_splat_call[l] {
                continue;
            }
            let cv = self.cx.eval_const_int_operand(self.instance, arg_op).or_else(|| {
                if let Operand::Copy(sp) | Operand::Move(sp) = arg_op {
                    if sp.projection.is_empty() {
                        return fn_const_int.get(&sp.local).copied();
                    }
                }
                None
            });
            if let Some(v) = cv {
                let (n, _, _) = self.simd_info(self.local_layouts[l]);
                let lanes = vec![v as u64; n];
                match &call_const_simd[l] {
                    None => call_const_simd[l] = Some(lanes),
                    Some(prev) if *prev == lanes => {}
                    Some(_) => non_splat_call[l] = true,
                }
            } else {
                non_splat_call[l] = true;
            }
        }
        let mut fn_const_simd: HashMap<Local, Vec<u64>> = HashMap::new();
        for (idx, lanes_opt) in call_const_simd.into_iter().enumerate() {
            if !addr_taken[idx] && !non_splat_call[idx] {
                if let Some(lanes) = lanes_opt {
                    fn_const_simd.insert(Local::from_usize(idx), lanes);
                }
            }
        }
        // Also recognize cross-BB constant SimdVector aggregates/repeats/transmutes
        // (even if assigned multiple times across BBs when every assignment writes identical lanes).
        let mut agg_const_simd: Vec<Option<Vec<u64>>> = vec![None; self.mir.local_decls.len()];
        let mut agg_non_const = vec![false; self.mir.local_decls.len()];
        let eval_int_c = |op: &Operand<'tcx>, map: &HashMap<Local, u128>| -> Option<u128> {
            if let Some(v) = self.cx.eval_const_int_operand(self.instance, op) {
                return Some(v);
            }
            if let Operand::Copy(sp) | Operand::Move(sp) = op {
                if sp.projection.is_empty() {
                    return map.get(&sp.local).copied();
                }
            }
            None
        };
        for (bb, bb_data) in self.mir.basic_blocks.iter_enumerated() {
            if self.bb_map[bb.as_usize()].is_null() {
                continue;
            }
            for stmt in &bb_data.statements {
                if let StatementKind::Assign(assign) = &stmt.kind {
                    let (p, rv) = assign.as_ref();
                    let l = p.local.as_usize();
                    if !p.projection.is_empty() || addr_taken[l] {
                        continue;
                    }
                    let dst_l = self.local_layouts[l];
                    if !matches!(dst_l.backend_repr, BackendRepr::SimdVector { .. }) {
                        continue;
                    }
                    let (n, et, _) = self.simd_info(dst_l);
                    let mask = match ty_byte_size(et) {
                        1 => 0xFFu64,
                        2 => 0xFFFFu64,
                        4 => 0xFFFF_FFFFu64,
                        _ => u64::MAX,
                    };
                    let lanes = match rv {
                        Rvalue::Repeat(op, _) => eval_int_c(op, &fn_const_int).map(|v| vec![(v as u64) & mask; n]),
                        Rvalue::Aggregate(kind, fields)
                            if matches!(kind.as_ref(), AggregateKind::Array(_) | AggregateKind::Adt(..))
                                && fields.len() == n =>
                        {
                            let mut out = Vec::with_capacity(n);
                            let mut ok = true;
                            for fop in fields.iter() {
                                if let Some(v) = eval_int_c(fop, &fn_const_int) {
                                    out.push((v as u64) & mask);
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok { Some(out) } else { None }
                        }
                        Rvalue::Cast(CastKind::Transmute, op @ Operand::Constant(_), _) => {
                            self.extract_const_simd_lanes_with(op, dst_l, &fn_const_simd)
                        }
                        Rvalue::Use(op @ Operand::Constant(_), _) => {
                            self.extract_const_simd_lanes_with(op, dst_l, &fn_const_simd)
                        }
                        _ => None,
                    };
                    match lanes {
                        Some(ls) => match &agg_const_simd[l] {
                            None => agg_const_simd[l] = Some(ls),
                            Some(prev) if *prev == ls => {}
                            Some(_) => agg_non_const[l] = true,
                        },
                        None => agg_non_const[l] = true,
                    }
                }
            }
            if let TerminatorKind::Call { destination, .. } = &bb_data.terminator.kind {
                agg_non_const[destination.local.as_usize()] = true;
            }
        }
        for (idx, lanes_opt) in agg_const_simd.into_iter().enumerate() {
            if !addr_taken[idx] && !agg_non_const[idx] {
                if let Some(lanes) = lanes_opt {
                    fn_const_simd.entry(Local::from_usize(idx)).or_insert(lanes);
                }
            }
        }
        // 3 passes to handle direct const -> transmute/copy chains
        for _ in 0..3 {
            for (idx, rv_opt) in single_rhs.iter().enumerate() {
                if assign_count[idx] != 1 || addr_taken[idx] {
                    continue;
                }
                let local = Local::from_usize(idx);
                if fn_const_simd.contains_key(&local) {
                    continue;
                }
                let dst_l = self.local_layouts[idx];
                if !matches!(dst_l.backend_repr, BackendRepr::SimdVector { .. }) {
                    continue;
                }
                let Some(rv) = rv_opt else { continue; };
                match rv {
                    Rvalue::Use(op, _) => {
                        if let Some(lanes) = self.extract_const_simd_lanes_with(op, dst_l, &fn_const_simd) {
                            fn_const_simd.insert(local, lanes);
                        }
                    }
                    Rvalue::Cast(CastKind::Transmute, op, _) => {
                        let lanes = match op {
                            Operand::Copy(sp) | Operand::Move(sp) if sp.projection.is_empty() => {
                                let src_l = self.local_layouts[sp.local.as_usize()];
                                if dst_l.size == src_l.size {
                                    self.retype_const_simd_lanes(sp.local, src_l, dst_l, &fn_const_simd)
                                } else {
                                    None
                                }
                            }
                            Operand::Constant(_) => self.extract_const_simd_lanes_with(op, dst_l, &fn_const_simd),
                            _ => None,
                        };
                        if let Some(lanes) = lanes {
                            fn_const_simd.insert(local, lanes);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Fast path: whole-function linear chains of integer_min/integer_max, cmp_le diamonds,
        // or overflow-elided arithmetic/shift chains feeding a 16B/32B fixed-size array return.
        if self.try_lower_whole_fn_array_chain() {
            return;
        }

        for (bb, bb_data) in self.mir.basic_blocks.iter_enumerated() {
            let fbb = self.bb_map[bb.as_usize()];
            if fbb.is_null() {
                continue;
            }
            self.cur_bb = fbb;
            self.bb_const_simd = fn_const_simd.clone();
            self.bb_splat_scalar.clear();
            self.bb_fn_ptr.clear();
            self.cur_bb_stmts = bb_data.statements.as_ptr();
            self.cur_bb_stmts_len = bb_data.statements.len();
            let mut stmt_idx = 0usize;
            while stmt_idx < bb_data.statements.len() {
                self.cur_bb_stmt_idx = stmt_idx;
                if self.cx.emit_debug_lines {
                    let loc = self.cx.intern_span(bb_data.statements[stmt_idx].source_info.span);
                    unsafe { (self.api.func_set_cur_loc)(self.ftlc_fn, loc) };
                }
                if let Some(next_idx) = self.try_lower_consecutive_store_casts(&bb_data.statements, stmt_idx) {
                    stmt_idx = next_idx;
                    continue;
                }
                self.lower_stmt(&bb_data.statements[stmt_idx]);
                stmt_idx += 1;
            }
            self.cur_bb_stmts = std::ptr::null();
            self.cur_bb_stmts_len = 0;
            self.cur_bb_stmt_idx = 0;
            if self.cx.emit_debug_lines {
                let loc = self.cx.intern_span(bb_data.terminator.source_info.span);
                unsafe { (self.api.func_set_cur_loc)(self.ftlc_fn, loc) };
            }
            self.lower_terminator(&bb_data.terminator);
        }
    }

    fn store_incoming_abi_arg(
        &self,
        kind: &ArgAbiKind,
        param_idx: &mut i32,
        layout: TyAndLayout<'tcx>,
        slot: Option<*mut FtlcInst>,
    ) {
        match *kind {
            ArgAbiKind::Ignore => {}
            ArgAbiKind::Direct(t) => {
                let arg = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, t as u8, *param_idx) };
                *param_idx += 1;
                if let Some(p) = slot {
                    self.store_val_to_ptr(p, layout, Val::Scalar(arg, t));
                }
            }
            ArgAbiKind::Pair(ta, tb) => {
                let a = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, ta as u8, *param_idx) };
                *param_idx += 1;
                let b = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, tb as u8, *param_idx) };
                *param_idx += 1;
                if let Some(p) = slot {
                    self.store_pair_to_ptr(p, layout, a, ta, b, tb);
                }
            }
            ArgAbiKind::Multi(ts, count) => {
                let mut off = 0i64;
                let base_align = layout.align.bytes().max(1) as u32;
                for k in 0..(count as usize) {
                    let t = ts[k];
                    let arg = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, t as u8, *param_idx) };
                    *param_idx += 1;
                    let sz = ty_byte_size(t);
                    if let Some(p) = slot {
                        let ep = self.emit_ptr_add(p, off);
                        self.emit_store(t, ep, arg, base_align.min(sz));
                    }
                    off += sz as i64;
                }
            }
            ArgAbiKind::WidePair { a_is_128, ta, b_is_128, tb, b_offset } => {
                let align = layout.align.bytes().max(1) as u32;
                if a_is_128 {
                    let lo = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, *param_idx) };
                    *param_idx += 1;
                    let hi = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, *param_idx) };
                    *param_idx += 1;
                    if let Some(p) = slot {
                        self.emit_store(FtlcTy::I64, p, lo, align.min(8));
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(p, 8), hi, align.min(8));
                    }
                } else {
                    let a = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, ta as u8, *param_idx) };
                    *param_idx += 1;
                    if let Some(p) = slot {
                        self.emit_store(ta, p, a, ty_byte_size(ta).min(align));
                    }
                }
                if b_is_128 {
                    let lo = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, *param_idx) };
                    *param_idx += 1;
                    let hi = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, *param_idx) };
                    *param_idx += 1;
                    if let Some(p) = slot {
                        let pb = self.emit_ptr_add(p, b_offset as i64);
                        self.emit_store(FtlcTy::I64, pb, lo, align.min(8));
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(pb, 8), hi, align.min(8));
                    }
                } else {
                    let b = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, tb as u8, *param_idx) };
                    *param_idx += 1;
                    if let Some(p) = slot {
                        let pb = self.emit_ptr_add(p, b_offset as i64);
                        self.emit_store(tb, pb, b, ty_byte_size(tb).min(align));
                    }
                }
            }
            ArgAbiKind::Indirect { size, align } => {
                let src = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, *param_idx) };
                *param_idx += 1;
                if let Some(dst) = slot {
                    if size > 0 {
                        self.emit_memcopy(dst, src, size as i64, align);
                    }
                }
            }
            ArgAbiKind::ByVal { size, align, qwords } => {
                for q in 0..qwords {
                    let arg = unsafe { (self.api.emit_arg)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, *param_idx) };
                    *param_idx += 1;
                    if let Some(dst) = slot {
                        let off = (q as u64) * 8;
                        let chunk = (size - off).min(8);
                        let p = self.emit_ptr_add(dst, off as i64);
                        self.store_int_bytes(p, arg, FtlcTy::I64, chunk, align.min(chunk as u32));
                    }
                }
            }
        }
    }

    fn store_int_bytes(&self, dst: *mut FtlcInst, v: *mut FtlcInst, vt: FtlcTy, nbytes: u64, align: u32) {
        if nbytes == 0 {
            return;
        }
        if matches!(nbytes, 1 | 2 | 4 | 8) {
            let mt = abi::int_ty_for_size(rustc_abi::Size::from_bytes(nbytes));
            let c = self.coerce_int(v, vt, mt, false);
            self.emit_store(mt, dst, c, align);
            return;
        }
        let v64 = self.coerce_int(v, vt, FtlcTy::I64, false);
        let mut off = 0u64;
        let mut rem = nbytes;
        while rem > 0 {
            let (chunk, cty) = if rem >= 4 {
                (4u64, FtlcTy::I32)
            } else if rem >= 2 {
                (2u64, FtlcTy::I16)
            } else {
                (1u64, FtlcTy::I8)
            };
            let shifted = if off == 0 {
                v64
            } else {
                self.emit_binop(BinOp::Shr, FtlcTy::I64, v64, self.emit_const(FtlcTy::I64, (off * 8) as i64))
            };
            let val = self.coerce_int(shifted, FtlcTy::I64, cty, false);
            let p = self.emit_ptr_add(dst, off as i64);
            self.emit_store(cty, p, val, align.min(chunk as u32));
            off += chunk;
            rem -= chunk;
        }
    }

    fn load_int_bytes(&self, src: *mut FtlcInst, nbytes: u64, align: u32) -> (*mut FtlcInst, FtlcTy) {
        if nbytes == 0 {
            return (self.emit_const(FtlcTy::I64, 0), FtlcTy::I64);
        }
        let out_ty = abi::int_ty_for_size(rustc_abi::Size::from_bytes(nbytes));
        if matches!(nbytes, 1 | 2 | 4 | 8) {
            let v = self.emit_load(out_ty, out_ty, false, src, align);
            return (v, out_ty);
        }
        let mut acc = self.emit_const(FtlcTy::I64, 0);
        let mut off = 0u64;
        let mut rem = nbytes;
        while rem > 0 {
            let (chunk, cty) = if rem >= 4 {
                (4u64, FtlcTy::I32)
            } else if rem >= 2 {
                (2u64, FtlcTy::I16)
            } else {
                (1u64, FtlcTy::I8)
            };
            let p = self.emit_ptr_add(src, off as i64);
            let part = self.emit_load(cty, cty, false, p, align.min(chunk as u32));
            let part64 = self.coerce_int(part, cty, FtlcTy::I64, false);
            let shifted = if off == 0 {
                part64
            } else {
                self.emit_binop(BinOp::Shl, FtlcTy::I64, part64, self.emit_const(FtlcTy::I64, (off * 8) as i64))
            };
            acc = self.emit_binop(BinOp::Or, FtlcTy::I64, acc, shifted);
            off += chunk;
            rem -= chunk;
        }
        let res = self.coerce_int(acc, FtlcTy::I64, out_ty, false);
        (res, out_ty)
    }

    fn store_pair_to_ptr(
        &self,
        ptr: *mut FtlcInst,
        layout: TyAndLayout<'tcx>,
        a: *mut FtlcInst,
        ta: FtlcTy,
        b: *mut FtlcInst,
        tb: FtlcTy,
    ) {
        let align = layout.align.bytes().max(1) as u32;
        if let BackendRepr::ScalarPair { a: sa, b: sb, b_offset } = layout.backend_repr {
            if abi::is_register_scalar_pair(sa, sb) {
                self.emit_store(ta, ptr, a, align);
                let ptr_b = self.emit_ptr_add(ptr, b_offset.bytes() as i64);
                self.emit_store(tb, ptr_b, b, ty_byte_size(tb).min(align));
                return;
            }
        }
        {
            let sz = layout.size.bytes();
            let off_b = ty_byte_size(ta) as u64;
            let first = sz.min(off_b);
            if abi::is_hfa_or_hva_ty(ta) {
                self.emit_store(ta, ptr, a, align);
            } else {
                self.store_int_bytes(ptr, a, ta, first, align);
            }
            if sz > off_b {
                let ptr_b = self.emit_ptr_add(ptr, off_b as i64);
                let align_b = align.min(ty_byte_size(tb)).max(1);
                if abi::is_hfa_or_hva_ty(tb) {
                    self.emit_store(tb, ptr_b, b, align_b);
                } else {
                    self.store_int_bytes(ptr_b, b, tb, sz - off_b, align_b);
                }
            }
        }
    }

    pub(crate) fn val_as_vec(&self, val: Val, layout: TyAndLayout<'tcx>) -> (*mut FtlcInst, FtlcTy) {
        let expected = match layout.size.bytes() {
            16 => FtlcTy::V128,
            32 if !self.cx.is_aarch64 => FtlcTy::V256,
            sz => panic!("val_as_vec on unsupported vector size {sz}"),
        };
        match val {
            Val::Scalar(v, vt) if vt == expected => (v, vt),
            _ => {
                let p = self.val_as_ptr(val, layout);
                let align = layout.align.bytes().max(1) as u32;
                let v = self.emit_load(expected, expected, false, p, align);
                (v, expected)
            }
        }
    }

    pub(crate) fn load_abi_pair_from_ptr(
        &self,
        ptr: *mut FtlcInst,
        layout: TyAndLayout<'tcx>,
        want_ta: FtlcTy,
        want_tb: FtlcTy,
    ) -> (*mut FtlcInst, *mut FtlcInst) {
        let align = layout.align.bytes().max(1) as u32;
        if let BackendRepr::ScalarPair { a: sa, b: sb, b_offset } = layout.backend_repr {
            if abi::is_register_scalar_pair(sa, sb) {
                let ta = abi::scalar_to_ftlc_ty(sa);
                let tb = abi::scalar_to_ftlc_ty(sb);
                let a = self.emit_load(ta, ta, abi::scalar_is_signed(sa), ptr, align);
                let pb = self.emit_ptr_add(ptr, b_offset.bytes() as i64);
                let b = self.emit_load(tb, tb, abi::scalar_is_signed(sb), pb, ty_byte_size(tb).min(align));
                let a_c = self.coerce_abi_scalar(a, ta, want_ta);
                let b_c = self.coerce_abi_scalar(b, tb, want_tb);
                return (a_c, b_c);
            }
        }
        let sz = layout.size.bytes();
        let off_b = ty_byte_size(want_ta) as u64;
        let a = if abi::is_hfa_or_hva_ty(want_ta) {
            self.emit_load(want_ta, want_ta, false, ptr, align)
        } else {
            let (v, vt) = self.load_int_bytes(ptr, sz.min(off_b), align);
            self.coerce_int(v, vt, want_ta, false)
        };
        let pb = self.emit_ptr_add(ptr, off_b as i64);
        let b = if sz <= off_b {
            if abi::is_float_ty(want_tb) {
                self.emit_fconst(want_tb, 0.0)
            } else if want_tb == FtlcTy::V128 {
                let z = self.emit_const(FtlcTy::I64, 0);
                unsafe {
                    (self.api.emit_vsplat)(
                        self.ftlc_fn,
                        self.cur_bb,
                        FtlcTy::V128 as u8,
                        FtlcTy::I64 as u8,
                        0,
                        z,
                    )
                }
            } else {
                self.emit_const(want_tb, 0)
            }
        } else if abi::is_hfa_or_hva_ty(want_tb) {
            let align_b = align.min(ty_byte_size(want_tb)).max(1);
            self.emit_load(want_tb, want_tb, false, pb, align_b)
        } else {
            let align_b = align.min(ty_byte_size(want_tb)).max(1);
            let (v, vt) = self.load_int_bytes(pb, sz - off_b, align_b);
            self.coerce_int(v, vt, want_tb, false)
        };
        (a, b)
    }

    pub(crate) fn coerce_abi_scalar(&self, v: *mut FtlcInst, from: FtlcTy, to: FtlcTy) -> *mut FtlcInst {
        if from == to {
            return v;
        }
        let from_fp = abi::is_float_ty(from);
        let to_fp = abi::is_float_ty(to);
        let from_vec = matches!(from, FtlcTy::V128 | FtlcTy::V256 | FtlcTy::V512);
        let to_vec = matches!(to, FtlcTy::V128 | FtlcTy::V256 | FtlcTy::V512);
        if from_vec || to_vec {
            return v;
        }
        if !from_fp && !to_fp {
            self.coerce_int(v, from, to, false)
        } else if from_fp != to_fp && ty_byte_size(from) == ty_byte_size(to) {
            self.emit_unop(UnOp::Bitcast, to, v)
        } else if !from_fp && to_fp {
            let same_int = abi::int_ty_for_size(rustc_abi::Size::from_bytes(ty_byte_size(to) as u64));
            let c = self.coerce_int(v, from, same_int, false);
            self.emit_unop(UnOp::Bitcast, to, c)
        } else if from_fp && !to_fp {
            let same_int = abi::int_ty_for_size(rustc_abi::Size::from_bytes(ty_byte_size(from) as u64));
            let bc = self.emit_unop(UnOp::Bitcast, same_int, v);
            self.coerce_int(bc, same_int, to, false)
        } else {
            v
        }
    }

    pub(crate) fn load_pair_from_ptr(&self, ptr: *mut FtlcInst, layout: TyAndLayout<'tcx>) -> (*mut FtlcInst, FtlcTy, *mut FtlcInst, FtlcTy) {
        let align = layout.align.bytes().max(1) as u32;
        let (sa, sb, off_b) = match layout.backend_repr {
            BackendRepr::ScalarPair { a, b, b_offset } if abi::is_register_scalar_pair(a, b) => (a, b, b_offset.bytes() as i64),
            _ => {
                let sz = layout.size.bytes();
                let (a, ta) = self.load_int_bytes(ptr, sz.min(8), align);
                let pb = self.emit_ptr_add(ptr, 8);
                let (b, tb) = if sz > 8 {
                    self.load_int_bytes(pb, sz - 8, align.min(8))
                } else {
                    (self.emit_const(FtlcTy::I64, 0), FtlcTy::I64)
                };
                return (a, ta, b, tb);
            }
        };
        let ta = abi::scalar_to_ftlc_ty(sa);
        let tb = abi::scalar_to_ftlc_ty(sb);
        let a = self.emit_load(ta, ta, abi::scalar_is_signed(sa), ptr, align);
        let pb = self.emit_ptr_add(ptr, off_b);
        let b = self.emit_load(tb, tb, abi::scalar_is_signed(sb), pb, ty_byte_size(tb).min(align));
        (a, ta, b, tb)
    }

    pub(crate) fn load_val_from_ptr(&self, ptr: *mut FtlcInst, layout: TyAndLayout<'tcx>) -> Val {
        if layout.is_zst() {
            return Val::Zst;
        }
        match layout.backend_repr {
            BackendRepr::Scalar(s) if abi::scalar_is_i128(s) => {
                let (lo, _, hi, _) = self.load_pair_from_ptr(ptr, layout);
                Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64)
            }
            BackendRepr::Scalar(s) if matches!(s.primitive(), rustc_abi::Primitive::Bool) => {
                let v = self.emit_load(FtlcTy::I32, FtlcTy::I8, false, ptr, layout.align.bytes() as u32);
                Val::Scalar(v, FtlcTy::I32)
            }
            BackendRepr::Scalar(s) => {
                let t = abi::scalar_to_ftlc_ty(s);
                let v = self.emit_load(t, t, abi::scalar_is_signed(s), ptr, layout.align.bytes() as u32);
                Val::Scalar(v, t)
            }
            BackendRepr::SimdVector { .. } => {
                if let Some(t) = abi::simd_ftlc_ty(layout.size, !self.cx.is_aarch64) {
                    let v = self.emit_load(t, t, false, ptr, layout.align.bytes() as u32);
                    Val::Scalar(v, t)
                } else {
                    Val::ByRef(ptr)
                }
            }
            BackendRepr::ScalarPair { a, b, .. } if abi::is_register_scalar_pair(a, b) => {
                let (a, ta, b, tb) = self.load_pair_from_ptr(ptr, layout);
                Val::Pair(a, ta, b, tb)
            }
            _ => Val::ByRef(ptr),
        }
    }

    pub(crate) fn store_val_to_ptr(&self, dst: *mut FtlcInst, layout: TyAndLayout<'tcx>, val: Val) {
        if layout.is_zst() {
            return;
        }
        let align = layout.align.bytes().max(1) as u32;
        match val {
            Val::Zst => {}
            Val::Scalar(v, vt) => {
                if matches!(layout.backend_repr, BackendRepr::Scalar(s) if matches!(s.primitive(), rustc_abi::Primitive::Bool)) {
                    let v32 = self.coerce_int(v, vt, FtlcTy::I32, false);
                    self.emit_store(FtlcTy::I8, dst, v32, align);
                    return;
                }
                let sz = layout.size.bytes();
                let is_vec = matches!(vt, FtlcTy::V128 | FtlcTy::V256 | FtlcTy::V512);
                if !abi::is_float_ty(vt) && !is_vec && !matches!(layout.backend_repr, BackendRepr::Scalar(_) | BackendRepr::SimdVector { .. }) && sz <= 8 {
                    self.store_int_bytes(dst, v, vt, sz, align);
                    return;
                }
                let mem_ty = match layout.backend_repr {
                    BackendRepr::Scalar(s) => abi::scalar_to_ftlc_ty(s),
                    BackendRepr::SimdVector { .. } => abi::simd_ftlc_ty(layout.size, !self.cx.is_aarch64).unwrap_or_else(|| abi::int_ty_for_size(layout.size)),
                    _ if abi::is_float_ty(vt) || is_vec => vt,
                    _ => abi::int_ty_for_size(layout.size),
                };
                let coerced = self.coerce_abi_scalar(v, vt, mem_ty);
                self.emit_store(mem_ty, dst, coerced, align);
            }
            Val::Pair(a, ta, b, tb) => {
                self.store_pair_to_ptr(dst, layout, a, ta, b, tb);
            }
            Val::ByRef(src) => {
                let sz = layout.size.bytes();
                if sz > 0 && src != dst {
                    self.emit_memcopy(dst, src, sz as i64, align);
                }
            }
        }
    }

    pub(crate) fn val_as_scalar(&self, val: Val, layout: TyAndLayout<'tcx>) -> (*mut FtlcInst, FtlcTy) {
        match val {
            Val::Scalar(v, t) => (v, t),
            Val::ByRef(ptr) => {
                let align = layout.align.bytes().max(1) as u32;
                match layout.backend_repr {
                    BackendRepr::Scalar(s) if matches!(s.primitive(), rustc_abi::Primitive::Bool) => {
                        let v = self.emit_load(FtlcTy::I32, FtlcTy::I8, false, ptr, align);
                        (v, FtlcTy::I32)
                    }
                    BackendRepr::Scalar(s) => {
                        let t = abi::scalar_to_ftlc_ty(s);
                        let v = self.emit_load(t, t, abi::scalar_is_signed(s), ptr, align);
                        (v, t)
                    }
                    BackendRepr::SimdVector { .. } => {
                        let t = abi::simd_ftlc_ty(layout.size, !self.cx.is_aarch64).expect("val_as_scalar on oversized SimdVector");
                        let v = self.emit_load(t, t, false, ptr, align);
                        (v, t)
                    }
                    _ => self.load_int_bytes(ptr, layout.size.bytes(), align),
                }
            }
            Val::Pair(a, ta, _, _) => (a, ta),
            Val::Zst => (self.emit_const(FtlcTy::I64, 0), FtlcTy::I64),
        }
    }

    pub(crate) fn val_as_ptr(&self, val: Val, layout: TyAndLayout<'tcx>) -> *mut FtlcInst {
        match val {
            Val::ByRef(p) => p,
            _ => {
                let sz = layout.size.bytes().max(1) as i64;
                let align = layout.align.bytes().max(1) as u32;
                let tmp = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, sz, align) };
                self.store_val_to_ptr(tmp, layout, val);
                tmp
            }
        }
    }

    pub(crate) fn lower_place(&mut self, place: Place<'tcx>) -> PlaceRef<'tcx> {
        let mut layout = self.local_layouts[place.local.as_usize()];
        let mut ptr = self.local_slots[place.local.as_usize()]
            .unwrap_or_else(|| self.emit_const(FtlcTy::I64, layout.align.bytes().max(1) as i64));
        let mut extra: Option<*mut FtlcInst> = None;

        for elem in place.projection {
            match elem {
                PlaceElem::Deref => {
                    let pointee_ty = layout.ty.builtin_deref(true).expect("Deref on non-pointer");
                    let pointee_layout = self.cx.layout_of(pointee_ty);
                    match layout.backend_repr {
                        BackendRepr::Scalar(_) => {
                            ptr = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, ptr, 8);
                            extra = None;
                        }
                        BackendRepr::ScalarPair { .. } => {
                            let (data_ptr, _, meta, _) = self.load_pair_from_ptr(ptr, layout);
                            ptr = data_ptr;
                            extra = Some(meta);
                        }
                        _ => panic!("unexpected deref layout {:?}", layout.backend_repr),
                    }
                    layout = pointee_layout;
                }
                PlaceElem::Field(field_idx, _ty) => {
                    let field_layout = layout.field(self.cx, field_idx.as_usize());
                    let offset = layout.fields.offset(field_idx.as_usize()).bytes() as i64;
                    if field_layout.is_unsized() {
                        if let Some(meta) = extra {
                            // Unsized field offset must be aligned to the dynamic alignment of the unsized tail
                            let (_, dyn_align) = self.unsized_size_and_align(field_layout.ty, field_layout, meta);
                            let c1 = self.emit_const(FtlcTy::I64, 1);
                            let mask = self.emit_binop(BinOp::Sub, FtlcTy::I64, dyn_align, c1);
                            let off_c = self.emit_const(FtlcTy::I64, offset);
                            let padded = self.emit_binop(BinOp::Add, FtlcTy::I64, off_c, mask);
                            let inv_mask = self.emit_unop(UnOp::Not, FtlcTy::I64, mask);
                            let real_off = self.emit_binop(BinOp::And, FtlcTy::I64, padded, inv_mask);
                            ptr = self.emit_binop(BinOp::Add, FtlcTy::I64, ptr, real_off);
                        } else {
                            ptr = self.emit_ptr_add(ptr, offset);
                        }
                    } else {
                        ptr = self.emit_ptr_add(ptr, offset);
                        extra = None;
                    }
                    layout = field_layout;
                }
                PlaceElem::Index(idx_local) => {
                    let elem_ty = layout.ty.builtin_index().expect("Index on non-indexable type");
                    let elem_layout = self.cx.layout_of(elem_ty);
                    let idx_layout = self.local_layouts[idx_local.as_usize()];
                    let idx_ptr = self.local_slots[idx_local.as_usize()].unwrap();
                    let (idx_v, idx_t) = self.val_as_scalar(self.load_val_from_ptr(idx_ptr, idx_layout), idx_layout);
                    let idx64 = self.coerce_int(idx_v, idx_t, FtlcTy::I64, false);
                    let elem_sz = elem_layout.size.bytes() as i64;
                    if elem_sz > 0 {
                        let byte_off = if elem_sz == 1 {
                            idx64
                        } else {
                            let c = self.emit_const(FtlcTy::I64, elem_sz);
                            self.emit_binop(BinOp::Mul, FtlcTy::I64, idx64, c)
                        };
                        ptr = self.emit_binop(BinOp::Add, FtlcTy::I64, ptr, byte_off);
                        unsafe { (self.api.inst_set_flags)(ptr, 0, 0, 1) };
                    }
                    extra = None;
                    layout = elem_layout;
                }
                PlaceElem::ConstantIndex { offset, min_length, from_end } => {
                    let elem_ty = layout.ty.builtin_index().expect("ConstantIndex on non-indexable");
                    let elem_layout = self.cx.layout_of(elem_ty);
                    let elem_sz = elem_layout.size.bytes() as i64;
                    let byte_off = if !from_end {
                        self.emit_const(FtlcTy::I64, offset as i64 * elem_sz)
                    } else if let Some(len) = extra {
                        let off_c = self.emit_const(FtlcTy::I64, offset as i64);
                        let idx = self.emit_binop(BinOp::Sub, FtlcTy::I64, len, off_c);
                        let sz_c = self.emit_const(FtlcTy::I64, elem_sz);
                        self.emit_binop(BinOp::Mul, FtlcTy::I64, idx, sz_c)
                    } else {
                        let arr_len = match layout.ty.kind() {
                            ty::Array(_, c) => c.try_to_target_usize(self.cx.tcx).unwrap_or(min_length),
                            _ => min_length,
                        };
                        self.emit_const(FtlcTy::I64, (arr_len - offset) as i64 * elem_sz)
                    };
                    if elem_sz > 0 {
                        ptr = self.emit_binop(BinOp::Add, FtlcTy::I64, ptr, byte_off);
                        unsafe { (self.api.inst_set_flags)(ptr, 0, 0, 1) };
                    }
                    extra = None;
                    layout = elem_layout;
                }
                PlaceElem::Subslice { from, to, from_end } => {
                    let elem_ty = layout.ty.builtin_index().expect("Subslice on non-slice");
                    let elem_layout = self.cx.layout_of(elem_ty);
                    let elem_sz = elem_layout.size.bytes() as i64;
                    if from > 0 && elem_sz > 0 {
                        ptr = self.emit_ptr_add(ptr, from as i64 * elem_sz);
                    }
                    if from_end {
                        let slice_ty = Ty::new_slice(self.cx.tcx, elem_ty);
                        let slice_layout = self.cx.layout_of(slice_ty);
                        let cur_len = if let Some(l) = extra {
                            l
                        } else if let ty::Array(_, c) = layout.ty.kind() {
                            self.emit_const(FtlcTy::I64, c.try_to_target_usize(self.cx.tcx).unwrap() as i64)
                        } else {
                            self.emit_const(FtlcTy::I64, 0)
                        };
                        let sub_c = self.emit_const(FtlcTy::I64, (from + to) as i64);
                        extra = Some(self.emit_binop(BinOp::Sub, FtlcTy::I64, cur_len, sub_c));
                        layout = slice_layout;
                    } else {
                        let new_arr = Ty::new_array(self.cx.tcx, elem_ty, to - from);
                        layout = self.cx.layout_of(new_arr);
                        extra = None;
                    }
                }
                PlaceElem::Downcast(_, variant_idx) => {
                    layout = layout.for_variant(self.cx, variant_idx);
                }
                PlaceElem::OpaqueCast(ty) => {
                    layout = self.cx.layout_of(self.monomorphize(ty));
                }
                PlaceElem::UnwrapUnsafeBinder(ty) => {
                    layout = self.cx.layout_of(self.monomorphize(ty));
                }
                _ => {}
            }
        }
        PlaceRef { ptr, extra, layout }
    }

    fn unsized_size_and_align(
        &self,
        ty: Ty<'tcx>,
        layout: TyAndLayout<'tcx>,
        meta: *mut FtlcInst,
    ) -> (*mut FtlcInst, *mut FtlcInst) {
        if layout.is_sized() {
            return (
                self.emit_const(FtlcTy::I64, layout.size.bytes() as i64),
                self.emit_const(FtlcTy::I64, layout.align.bytes() as i64),
            );
        }
        match ty.kind() {
            ty::Slice(elem_ty) => {
                let el = self.cx.layout_of(elem_ty);
                let esz = el.size.bytes() as i64;
                let sz = if esz == 1 {
                    meta
                } else {
                    self.emit_binop(BinOp::Mul, FtlcTy::I64, meta, self.emit_const(FtlcTy::I64, esz))
                };
                let al = self.emit_const(FtlcTy::I64, el.align.bytes() as i64);
                (sz, al)
            }
            ty::Str => (meta, self.emit_const(FtlcTy::I64, 1)),
            ty::Dynamic(_, _) => {
                let sz_ptr = self.emit_ptr_add(meta, 8);
                let sz = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, sz_ptr, 8);
                let al_ptr = self.emit_ptr_add(meta, 16);
                let al = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, al_ptr, 8);
                (sz, al)
            }
            _ => {
                // Unsized struct/tuple whose last field is unsized (e.g. ArcInner<dyn Trait>)
                let nfields = layout.fields.count();
                if nfields == 0 {
                    return (
                        self.emit_const(FtlcTy::I64, layout.size.bytes() as i64),
                        self.emit_const(FtlcTy::I64, layout.align.bytes() as i64),
                    );
                }
                let last = nfields - 1;
                let tail_layout = layout.field(self.cx, last);
                let (tail_sz, tail_al) = self.unsized_size_and_align(tail_layout.ty, tail_layout, meta);
                let head_sz = self.emit_const(FtlcTy::I64, layout.size.bytes() as i64);
                let head_al = self.emit_const(FtlcTy::I64, layout.align.bytes() as i64);
                let gt = self.emit_binop(BinOp::Ugt, FtlcTy::I32, tail_al, head_al);
                let total_al = unsafe {
                    (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, gt, tail_al, head_al)
                };
                // Round head_sz up to tail_al, add tail_sz, then round up to total_al
                let c1 = self.emit_const(FtlcTy::I64, 1);
                let tmask = self.emit_binop(BinOp::Sub, FtlcTy::I64, tail_al, c1);
                let unaligned = self.emit_binop(
                    BinOp::Add,
                    FtlcTy::I64,
                    self.emit_binop(
                        BinOp::And,
                        FtlcTy::I64,
                        self.emit_binop(BinOp::Add, FtlcTy::I64, head_sz, tmask),
                        self.emit_unop(UnOp::Not, FtlcTy::I64, tmask),
                    ),
                    tail_sz,
                );
                let amask = self.emit_binop(BinOp::Sub, FtlcTy::I64, total_al, c1);
                let total_sz = self.emit_binop(
                    BinOp::And,
                    FtlcTy::I64,
                    self.emit_binop(BinOp::Add, FtlcTy::I64, unaligned, amask),
                    self.emit_unop(UnOp::Not, FtlcTy::I64, amask),
                );
                (total_sz, total_al)
            }
        }
    }

    pub(crate) fn lower_operand(&mut self, op: &Operand<'tcx>) -> (Val, TyAndLayout<'tcx>) {
        match op {
            Operand::Copy(p) | Operand::Move(p) => {
                let pr = self.lower_place(*p);
                let val = self.load_val_from_ptr(pr.ptr, pr.layout);
                (val, pr.layout)
            }
            Operand::Constant(cbox) => {
                let ConstOperand { const_, .. } = cbox.as_ref();
                let c = self.monomorphize(*const_);
                let ty = c.ty();
                let layout = self.cx.layout_of(ty);
                if layout.is_zst() {
                    return (Val::Zst, layout);
                }
                let val = match c {
                    Const::Val(cv, _) => self.lower_const_value(cv, layout),
                    Const::Unevaluated(uv, _) => {
                        let cv = self
                            .cx
                            .tcx
                            .const_eval_resolve(self.cx.typing_env(), uv, rustc_span::DUMMY_SP)
                            .expect("const_eval_resolve failed");
                        self.lower_const_value(cv, layout)
                    }
                    Const::Ty(_, ct) => {
                        let cv = self.cx.tcx.valtree_to_const_val(ct.try_to_value().unwrap());
                        self.lower_const_value(cv, layout)
                    }
                };
                (val, layout)
            }
            Operand::RuntimeChecks(checks) => {
                let l = self.cx.layout_of(self.cx.tcx.types.bool);
                let v = i64::from(checks.value(self.cx.tcx.sess));
                (Val::Scalar(self.emit_const(FtlcTy::I32, v), FtlcTy::I32), l)
            }
        }
    }

    fn lower_mir_scalar(&mut self, s: MirScalar, ty: FtlcTy) -> *mut FtlcInst {
        match s {
            MirScalar::Int(si) => {
                let bits = si.to_bits(si.size());
                match ty {
                    FtlcTy::F32 => {
                        let u = bits as u32;
                        // Preserve exact signaling/payload NaN bits (cvtss2sd via `as f64` quiets sNaNs).
                        if (u & 0x7f80_0000) == 0x7f80_0000 && (u & 0x007f_ffff) != 0 {
                            let raw = self.emit_const(FtlcTy::I32, (u as i32) as i64);
                            self.emit_unop(UnOp::Bitcast, FtlcTy::F32, raw)
                        } else {
                            self.emit_fconst(FtlcTy::F32, f32::from_bits(u) as f64)
                        }
                    }
                    FtlcTy::F64 => self.emit_fconst(FtlcTy::F64, f64::from_bits(bits as u64)),
                    _ => self.emit_const(ty, bits as i64),
                }
            }
            MirScalar::Ptr(ptr, _) => {
                let (prov, offset) = ptr.prov_and_relative_offset();
                if matches!(self.cx.tcx.global_alloc(prov.alloc_id()), rustc_middle::mir::interpret::GlobalAlloc::TypeId { .. }) {
                    return self.emit_const(ty, offset.bytes() as i64);
                }
                let g_idx = self.cx.get_or_define_alloc_id(prov.alloc_id());
                let base = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g_idx) };
                self.emit_ptr_add(base, offset.bytes() as i64)
            }
        }
    }

    fn lower_const_value(&mut self, cv: ConstValue, layout: TyAndLayout<'tcx>) -> Val {
        if layout.is_zst() {
            return Val::Zst;
        }
        match cv {
            ConstValue::ZeroSized => Val::Zst,
            ConstValue::Scalar(s) => {
                if abi::layout_is_i128(layout) {
                    if let MirScalar::Int(si) = s {
                        let bits = si.to_bits(si.size());
                        let lo = self.emit_const(FtlcTy::I64, (bits as u64) as i64);
                        let hi = self.emit_const(FtlcTy::I64, ((bits >> 64) as u64) as i64);
                        return Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64);
                    }
                }
                let t = match layout.backend_repr {
                    BackendRepr::Scalar(sc) if matches!(sc.primitive(), rustc_abi::Primitive::Bool) => FtlcTy::I32,
                    BackendRepr::Scalar(sc) => abi::scalar_to_ftlc_ty(sc),
                    BackendRepr::SimdVector { .. } => abi::simd_ftlc_ty(layout.size, !self.cx.is_aarch64).unwrap_or_else(|| abi::int_ty_for_size(layout.size)),
                    _ => abi::int_ty_for_size(layout.size),
                };
                Val::Scalar(self.lower_mir_scalar(s, t), t)
            }
            ConstValue::Slice { alloc_id, meta } => {
                let g_idx = self.cx.get_or_define_alloc_id(alloc_id);
                let base = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g_idx) };
                let len = self.emit_const(FtlcTy::I64, meta as i64);
                Val::Pair(base, FtlcTy::I64, len, FtlcTy::I64)
            }
            ConstValue::Indirect { alloc_id, offset } => {
                let g_idx = self.cx.get_or_define_alloc_id(alloc_id);
                let base = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g_idx) };
                let ptr = self.emit_ptr_add(base, offset.bytes() as i64);
                self.load_val_from_ptr(ptr, layout)
            }
        }
    }

    fn lower_stmt(&mut self, stmt: &mir::Statement<'tcx>) {
        match &stmt.kind {
            StatementKind::Assign(assign) => {
                let (place, rvalue) = assign.as_ref();
                self.bb_const_simd.remove(&place.local);
                self.bb_splat_scalar.remove(&place.local);
                if place.projection.is_empty() {
                    match rvalue {
                        Rvalue::Cast(CastKind::PointerCoercion(PointerCoercion::ReifyFnPointer(_), _), op, _) => {
                            let op_ty = self.monomorphize(op.ty(self.mir, self.cx.tcx));
                            if let ty::FnDef(def_id, args) = op_ty.kind() {
                                let inst = Instance::expect_resolve(
                                    self.cx.tcx,
                                    self.cx.typing_env(),
                                    def_id,
                                    args.skip_binder(),
                                    rustc_span::DUMMY_SP,
                                );
                                let target = self.cx.get_or_declare_fn(inst);
                                self.bb_fn_ptr.insert(place.local, target);
                            } else {
                                self.bb_fn_ptr.remove(&place.local);
                            }
                        }
                        Rvalue::Cast(CastKind::PointerCoercion(PointerCoercion::ClosureFnPointer(_), _), op, _) => {
                            let op_ty = self.monomorphize(op.ty(self.mir, self.cx.tcx));
                            if let ty::Closure(def_id, args) = op_ty.kind() {
                                let inst = Instance::resolve_closure(self.cx.tcx, def_id, args, ty::ClosureKind::FnOnce);
                                let target = self.cx.get_or_declare_fn(inst);
                                self.bb_fn_ptr.insert(place.local, target);
                            } else {
                                self.bb_fn_ptr.remove(&place.local);
                            }
                        }
                        Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp), _) if sp.projection.is_empty() => {
                            if let Some(&t) = self.bb_fn_ptr.get(&sp.local) {
                                self.bb_fn_ptr.insert(place.local, t);
                            } else {
                                self.bb_fn_ptr.remove(&place.local);
                            }
                        }
                        _ => {
                            self.bb_fn_ptr.remove(&place.local);
                        }
                    }
                }
                match rvalue {
                    Rvalue::Ref(_, mir::BorrowKind::Mut { .. }, ref_p) => {
                        self.bb_fn_ptr.remove(&ref_p.local);
                    }
                    Rvalue::RawPtr(kind, ref_p) if matches!(kind, mir::RawPtrKind::Mut) => {
                        self.bb_fn_ptr.remove(&ref_p.local);
                    }
                    _ => {}
                }
                if place.projection.is_empty() {
                    if let Rvalue::Use(op, _) = rvalue {
                        let dst_l = self.local_layouts[place.local.as_usize()];
                        if matches!(dst_l.backend_repr, BackendRepr::SimdVector { .. }) {
                            if let Some(lanes) = self.extract_const_simd_lanes(op, dst_l) {
                                self.bb_const_simd.insert(place.local, lanes);
                            } else if let Operand::Copy(sp) | Operand::Move(sp) = op {
                                if sp.projection.is_empty() {
                                    if let Some(lanes) = self.bb_const_simd.get(&sp.local).cloned() {
                                        self.bb_const_simd.insert(place.local, lanes);
                                    }
                                    if let Some(&sc) = self.bb_splat_scalar.get(&sp.local) {
                                        self.bb_splat_scalar.insert(place.local, sc);
                                    }
                                }
                            }
                        }
                    } else if let Rvalue::Cast(CastKind::Transmute, op, _) = rvalue {
                        if let Operand::Copy(sp) | Operand::Move(sp) = op {
                            if sp.projection.is_empty() {
                                let dst_l = self.local_layouts[place.local.as_usize()];
                                let src_l = self.local_layouts[sp.local.as_usize()];
                                if matches!(dst_l.backend_repr, BackendRepr::SimdVector { .. })
                                    && dst_l.size == src_l.size
                                {
                                    if let Some(lanes) = self.extract_const_simd_lanes_retyped(sp.local, src_l, dst_l) {
                                        self.bb_const_simd.insert(place.local, lanes);
                                    }
                                }
                            }
                        }
                    }
                }
                let dst = self.lower_place(*place);
                self.lower_rvalue_into(dst, rvalue);
            }
            StatementKind::SetDiscriminant { place, variant_index } => {
                let dst = self.lower_place(**place);
                self.write_discriminant(dst, *variant_index);
            }
            StatementKind::StorageLive(_)
            | StatementKind::StorageDead(_)
            | StatementKind::StorageAlloc(_)
            | StatementKind::Nop
            | StatementKind::FakeRead(_)
            | StatementKind::AscribeUserType(_, _)
            | StatementKind::Coverage(_)
            | StatementKind::ConstEvalCounter
            | StatementKind::PlaceMention(_)
            | StatementKind::BackwardIncompatibleDropHint { .. } => {}
            StatementKind::Intrinsic(intr) => match intr.as_ref() {
                mir::NonDivergingIntrinsic::Assume(_) => {}
                mir::NonDivergingIntrinsic::CopyNonOverlapping(cno) => {
                    let (src_v, src_l) = self.lower_operand(&cno.src);
                    let (dst_v, dst_l) = self.lower_operand(&cno.dst);
                    let (src_p, _) = self.val_as_scalar(src_v, src_l);
                    let (dst_p, _) = self.val_as_scalar(dst_v, dst_l);
                    let elem_ty = cno.src.ty(self.mir, self.cx.tcx);
                    let elem_ty = self.monomorphize(elem_ty).builtin_deref(true).unwrap();
                    let elem_layout = self.cx.layout_of(elem_ty);
                    let elem_sz = elem_layout.size.bytes();
                    if let Some(cnt) = self.cx.eval_const_int_operand(self.instance, &cno.count) {
                        let total = cnt.saturating_mul(elem_sz as u128);
                        if total == 0 {
                            return;
                        }
                        if total <= 64 {
                            let align = elem_layout.align.bytes().max(1) as u32;
                            self.emit_memcopy(dst_p, src_p, total as i64, align);
                            return;
                        }
                    }
                    let (cnt_v, cnt_l) = self.lower_operand(&cno.count);
                    let (cnt_i, cnt_t) = self.val_as_scalar(cnt_v, cnt_l);
                    let cnt64 = self.coerce_int(cnt_i, cnt_t, FtlcTy::I64, false);
                    let esz = self.emit_const(FtlcTy::I64, elem_sz as i64);
                    let nbytes = if elem_sz == 1 {
                        cnt64
                    } else {
                        self.emit_binop(BinOp::Mul, FtlcTy::I64, cnt64, esz)
                    };
                    let memcpy = self.cx.get_or_declare_extern_c("memcpy", FtlcTy::I64, &[FtlcTy::I64, FtlcTy::I64, FtlcTy::I64]);
                    unsafe {
                        (self.api.emit_call)(self.ftlc_fn, self.cur_bb, memcpy, FtlcTy::I64 as u8, [dst_p, src_p, nbytes].as_ptr(), 3);
                    }
                }
            },
        }
    }

    fn write_discriminant(&self, dst: PlaceRef<'tcx>, variant_idx: rustc_abi::VariantIdx) {
        match &dst.layout.variants {
            Variants::Empty | Variants::Single { .. } => {}
            Variants::Multiple { tag, tag_encoding, tag_field, .. } => {
                let tag_off = dst.layout.fields.offset(tag_field.as_usize()).bytes() as i64;
                let tag_ptr = self.emit_ptr_add(dst.ptr, tag_off);
                if abi::scalar_is_i128(*tag) {
                    let val: Option<u128> = match tag_encoding {
                        TagEncoding::Direct => Some(
                            dst.layout
                                .ty
                                .discriminant_for_variant(self.cx.tcx, variant_idx)
                                .map(|d| d.val)
                                .unwrap_or(variant_idx.as_u32() as u128),
                        ),
                        TagEncoding::Niche { untagged_variant, niche_variants, niche_start } => {
                            if variant_idx != *untagged_variant {
                                let relative = variant_idx.as_u32() - niche_variants.start.as_u32();
                                Some(niche_start.wrapping_add(relative as u128))
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(v) = val {
                        let align = dst.layout.align.bytes().max(1).min(8) as u32;
                        let lo = self.emit_const(FtlcTy::I64, (v as u64) as i64);
                        let hi = self.emit_const(FtlcTy::I64, ((v >> 64) as u64) as i64);
                        self.emit_store(FtlcTy::I64, tag_ptr, lo, align);
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(tag_ptr, 8), hi, align);
                    }
                    return;
                }
                let tag_ty = abi::scalar_to_ftlc_ty(*tag);
                match tag_encoding {
                    TagEncoding::Direct => {
                        let discr = dst
                            .layout
                            .ty
                            .discriminant_for_variant(self.cx.tcx, variant_idx)
                            .map(|d| d.val)
                            .unwrap_or(variant_idx.as_u32() as u128);
                        let c = self.emit_const(tag_ty, discr as i64);
                        self.emit_store(tag_ty, tag_ptr, c, ty_byte_size(tag_ty));
                    }
                    TagEncoding::Niche { untagged_variant, niche_variants, niche_start } => {
                        if variant_idx != *untagged_variant {
                            let relative = variant_idx.as_u32() - niche_variants.start.as_u32();
                            let val = niche_start.wrapping_add(relative as u128);
                            let c = self.emit_const(tag_ty, val as i64);
                            self.emit_store(tag_ty, tag_ptr, c, ty_byte_size(tag_ty));
                        }
                    }
                }
            }
        }
    }

    fn lower_rvalue_into(&mut self, dst: PlaceRef<'tcx>, rvalue: &Rvalue<'tcx>) {
        if dst.layout.is_zst() {
            return;
        }
        match rvalue {
            Rvalue::Use(op, _) => {
                let (v, _) = self.lower_operand(op);
                self.store_val_to_ptr(dst.ptr, dst.layout, v);
            }
            Rvalue::ThreadLocalRef(def_id) => {
                let g = self.cx.declare_or_get_static(*def_id, true);
                let p = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(p, FtlcTy::I64));
            }
            Rvalue::Ref(_, _, place) | Rvalue::RawPtr(_, place) => {
                let pr = self.lower_place(*place);
                if let Some(meta) = pr.extra {
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(pr.ptr, FtlcTy::I64, meta, FtlcTy::I64));
                } else {
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(pr.ptr, FtlcTy::I64));
                }
            }
            Rvalue::Repeat(op, count) => {
                let n = self.monomorphize(*count).try_to_target_usize(self.cx.tcx).unwrap();
                let (v, elem_layout) = self.lower_operand(op);
                let elem_sz = elem_layout.size.bytes();
                if elem_sz == 0 || n == 0 {
                    return;
                }
                if self.try_emit_array_splat_val(
                    dst.ptr,
                    dst.layout.align.bytes().max(1) as u32,
                    elem_layout.ty,
                    n,
                    op,
                ) {
                    return;
                }
                if n > 16 {
                    let is_zero_const = match op {
                        Operand::Constant(cbox) => matches!(
                            cbox.const_,
                            Const::Val(ConstValue::Scalar(MirScalar::Int(si)), _) if si.is_null()
                        ),
                        _ => false,
                    };
                    if is_zero_const {
                        let memset = self.cx.get_or_declare_extern_c("memset", FtlcTy::I64, &[FtlcTy::I64, FtlcTy::I32, FtlcTy::I64]);
                        let z = self.emit_const(FtlcTy::I32, 0);
                        let tot = self.emit_const(FtlcTy::I64, (n * elem_sz) as i64);
                        unsafe {
                            (self.api.emit_call)(self.ftlc_fn, self.cur_bb, memset, FtlcTy::I64 as u8, [dst.ptr, z, tot].as_ptr(), 3);
                        }
                        return;
                    }
                }
                for i in 0..n {
                    let ep = self.emit_ptr_add(dst.ptr, (i * elem_sz) as i64);
                    self.store_val_to_ptr(ep, elem_layout, v);
                }
            }
            Rvalue::BinaryOp(op, ops) => {
                let (lhs_op, rhs_op) = ops.as_ref();
                let (lv, ll) = self.lower_operand(lhs_op);
                let (rv, rl) = self.lower_operand(rhs_op);
                if matches!(op, MirBinOp::AddWithOverflow | MirBinOp::SubWithOverflow | MirBinOp::MulWithOverflow) {
                    if abi::layout_is_i128(ll) {
                        self.lower_i128_checked_binop(*op, lv, ll, rv, rl, dst);
                        return;
                    }
                    let (li, lt) = self.val_as_scalar(lv, ll);
                    let (ri, rt) = self.val_as_scalar(rv, rl);
                    let signed = ty_is_signed(ll.ty);
                    let ri = self.coerce_int(ri, rt, lt, signed);
                    let (arith_op, ovf_kind) = match (op, signed) {
                        (MirBinOp::AddWithOverflow, true) => (BinOp::Add, OvfKind::AddSigned),
                        (MirBinOp::AddWithOverflow, false) => (BinOp::Add, OvfKind::AddUnsigned),
                        (MirBinOp::SubWithOverflow, true) => (BinOp::Sub, OvfKind::SubSigned),
                        (MirBinOp::SubWithOverflow, false) => (BinOp::Sub, OvfKind::SubUnsigned),
                        (MirBinOp::MulWithOverflow, true) => (BinOp::Mul, OvfKind::MulSigned),
                        (MirBinOp::MulWithOverflow, false) => (BinOp::Mul, OvfKind::MulUnsigned),
                        _ => unreachable!(),
                    };
                    let (res, ovf) = self.emit_checked_int_binop(arith_op, ovf_kind, lt, signed, li, ri);
                    let ovf8 = self.coerce_int(ovf, FtlcTy::I32, FtlcTy::I8, false);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(res, lt, ovf8, FtlcTy::I8));
                    return;
                }
                if abi::layout_is_i128(ll) {
                    let res = self.lower_i128_binop(*op, lv, ll, rv, rl, dst.layout);
                    self.store_val_to_ptr(dst.ptr, dst.layout, res);
                    return;
                }
                let res = self.lower_binop(*op, lv, ll, rv, rl, dst.layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, res);
            }
            Rvalue::UnaryOp(op, operand) => {
                let (v, l) = self.lower_operand(operand);
                if abi::layout_is_i128(l) {
                    let (lo, hi) = self.val_as_i128(v, l);
                    let res = match op {
                        MirUnOp::Not => Val::Pair(
                            self.emit_unop(UnOp::Not, FtlcTy::I64, lo),
                            FtlcTy::I64,
                            self.emit_unop(UnOp::Not, FtlcTy::I64, hi),
                            FtlcTy::I64,
                        ),
                        MirUnOp::Neg => {
                            let c0 = self.emit_const(FtlcTy::I64, 0);
                            let nlo = self.emit_binop(BinOp::Sub, FtlcTy::I64, c0, lo);
                            let borrow32 = self.emit_binop(BinOp::Ne, FtlcTy::I32, lo, c0);
                            let borrow = self.coerce_int(borrow32, FtlcTy::I32, FtlcTy::I64, false);
                            let nhi = self.emit_binop(BinOp::Sub, FtlcTy::I64, self.emit_binop(BinOp::Sub, FtlcTy::I64, c0, hi), borrow);
                            Val::Pair(nlo, FtlcTy::I64, nhi, FtlcTy::I64)
                        }
                        MirUnOp::PtrMetadata => Val::Zst,
                    };
                    self.store_val_to_ptr(dst.ptr, dst.layout, res);
                    return;
                }
                match op {
                    MirUnOp::PtrMetadata => {
                        let meta = match v {
                            Val::Pair(_, _, m, mt) => Val::Scalar(m, mt),
                            _ => Val::Zst,
                        };
                        self.store_val_to_ptr(dst.ptr, dst.layout, meta);
                    }
                    MirUnOp::Not => {
                        let (vi, vt) = self.val_as_scalar(v, l);
                        if l.ty.is_bool() {
                            let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                            let zero = self.emit_const(FtlcTy::I32, 0);
                            let res = self.emit_binop(BinOp::Eq, FtlcTy::I32, v32, zero);
                            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I32));
                        } else {
                            let res = self.emit_unop(UnOp::Not, vt, vi);
                            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                        }
                    }
                    MirUnOp::Neg => {
                        let (vi, vt) = self.val_as_scalar(v, l);
                        let uop = if abi::is_float_ty(vt) { UnOp::FNeg } else { UnOp::Neg };
                        let res = self.emit_unop(uop, vt, vi);
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                    }
                }
            }
            Rvalue::Cast(kind, operand, target_ty) => {
                let target_ty = self.monomorphize(*target_ty);
                let target_layout = self.cx.layout_of(target_ty);
                let (v, src_layout) = self.lower_operand(operand);
                let res = self.lower_cast(*kind, v, src_layout, target_layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, res);
            }
            Rvalue::Discriminant(place) => {
                let pr = self.lower_place(*place);
                let discr_val = self.read_discriminant(pr, dst.layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, discr_val);
            }
            Rvalue::Aggregate(kind_box, fields) => match kind_box.as_ref() {
                AggregateKind::Array(elem_ty) => {
                    let bb_stmts: &[mir::Statement<'tcx>] = if !self.cur_bb_stmts.is_null() && self.cur_bb_stmt_idx > 0 && self.cur_bb_stmt_idx <= self.cur_bb_stmts_len {
                        unsafe { std::slice::from_raw_parts(self.cur_bb_stmts, self.cur_bb_stmt_idx) }
                    } else {
                        &[]
                    };
                    if self.try_lower_array_aggregate_simd(
                        dst.ptr,
                        dst.layout.align.bytes().max(1) as u32,
                        *elem_ty,
                        fields.raw.as_slice(),
                        bb_stmts,
                    ) {
                        return;
                    }
                    let elem_layout = self.cx.layout_of(self.monomorphize(*elem_ty));
                    let elem_sz = elem_layout.size.bytes();
                    for (i, fop) in fields.iter().enumerate() {
                        let (fv, _) = self.lower_operand(fop);
                        if elem_sz > 0 {
                            let fp = self.emit_ptr_add(dst.ptr, (i as u64 * elem_sz) as i64);
                            self.store_val_to_ptr(fp, elem_layout, fv);
                        }
                    }
                }
                AggregateKind::Tuple | AggregateKind::Closure(..) | AggregateKind::CoroutineClosure(..) => {
                    for (i, fop) in fields.iter().enumerate() {
                        let (fv, fl) = self.lower_operand(fop);
                        let off = dst.layout.fields.offset(i).bytes() as i64;
                        let fp = self.emit_ptr_add(dst.ptr, off);
                        self.store_val_to_ptr(fp, fl, fv);
                    }
                }
                AggregateKind::Coroutine(..) => {
                    for (i, fop) in fields.iter().enumerate() {
                        let (fv, fl) = self.lower_operand(fop);
                        let off = dst.layout.fields.offset(i).bytes() as i64;
                        let fp = self.emit_ptr_add(dst.ptr, off);
                        self.store_val_to_ptr(fp, fl, fv);
                    }
                    self.write_discriminant(dst, rustc_abi::VariantIdx::ZERO);
                }
                AggregateKind::Adt(_def_id, variant_idx, _args, _user_ty, active_field) => {
                    let var_layout = dst.layout.for_variant(self.cx, *variant_idx);
                    if let Some(af) = active_field {
                        let (fv, fl) = self.lower_operand(&fields[FieldIdx::from_u32(0)]);
                        let off = var_layout.fields.offset(af.as_usize()).bytes() as i64;
                        let fp = self.emit_ptr_add(dst.ptr, off);
                        self.store_val_to_ptr(fp, fl, fv);
                    } else {
                        for (i, fop) in fields.iter().enumerate() {
                            let (fv, fl) = self.lower_operand(fop);
                            let off = var_layout.fields.offset(i).bytes() as i64;
                            let fp = self.emit_ptr_add(dst.ptr, off);
                            self.store_val_to_ptr(fp, fl, fv);
                        }
                        self.write_discriminant(dst, *variant_idx);
                    }
                }
                AggregateKind::RawPtr(_, _) => {
                    let (p_v, p_l) = self.lower_operand(&fields[FieldIdx::from_u32(0)]);
                    let (m_v, m_l) = self.lower_operand(&fields[FieldIdx::from_u32(1)]);
                    let (pi, pt) = self.val_as_scalar(p_v, p_l);
                    if m_l.is_zst() {
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(pi, pt));
                    } else {
                        let (mi, mt) = self.val_as_scalar(m_v, m_l);
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(pi, pt, mi, mt));
                    }
                }
            },
            Rvalue::CopyForDeref(place) => {
                let pr = self.lower_place(*place);
                let v = self.load_val_from_ptr(pr.ptr, pr.layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, v);
            }
            Rvalue::WrapUnsafeBinder(op, _) => {
                let (v, _) = self.lower_operand(op);
                self.store_val_to_ptr(dst.ptr, dst.layout, v);
            }
            other => panic!("unsupported Rvalue in FTLC backend: {other:?}"),
        }
    }

    fn read_discriminant(&self, src: PlaceRef<'tcx>, dst_layout: TyAndLayout<'tcx>) -> Val {
        let dst_ty = abi::layout_scalar_ty(dst_layout).unwrap_or(FtlcTy::I64);
        match &src.layout.variants {
            Variants::Empty => Val::Scalar(self.emit_const(dst_ty, 0), dst_ty),
            Variants::Single { index } => {
                let d = src
                    .layout
                    .ty
                    .discriminant_for_variant(self.cx.tcx, *index)
                    .map(|d| d.val as i64)
                    .unwrap_or(index.as_u32() as i64);
                Val::Scalar(self.emit_const(dst_ty, d), dst_ty)
            }
            Variants::Multiple { tag, tag_encoding, tag_field, .. } => {
                let tag_off = src.layout.fields.offset(tag_field.as_usize()).bytes() as i64;
                let tag_signed = abi::scalar_is_signed(*tag);
                let tag_ptr = self.emit_ptr_add(src.ptr, tag_off);
                if abi::scalar_is_i128(*tag) {
                    let align = src.layout.align.bytes().max(1).min(8) as u32;
                    let raw_lo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, tag_ptr, align);
                    let raw_hi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(tag_ptr, 8), align);
                    match tag_encoding {
                        TagEncoding::Direct => {
                            if abi::layout_is_i128(dst_layout) {
                                return Val::Pair(raw_lo, FtlcTy::I64, raw_hi, FtlcTy::I64);
                            }
                            let v = self.coerce_int(raw_lo, FtlcTy::I64, dst_ty, tag_signed);
                            return Val::Scalar(v, dst_ty);
                        }
                        TagEncoding::Niche { untagged_variant, niche_variants, niche_start } => {
                            let ncount = (niche_variants.last.as_u32() - niche_variants.start.as_u32()) as u128;
                            let untagged_d = src
                                .layout
                                .ty
                                .discriminant_for_variant(self.cx.tcx, *untagged_variant)
                                .map(|d| d.val)
                                .unwrap_or(untagged_variant.as_u32() as u128);
                            let ns_lo = self.emit_const(FtlcTy::I64, (*niche_start as u64) as i64);
                            let ns_hi = self.emit_const(FtlcTy::I64, ((*niche_start >> 64) as u64) as i64);
                            if ncount == 0 {
                                let nd = src
                                    .layout
                                    .ty
                                    .discriminant_for_variant(self.cx.tcx, niche_variants.start)
                                    .map(|d| d.val)
                                    .unwrap_or(niche_variants.start.as_u32() as u128);
                                let eq_lo = self.emit_binop(BinOp::Eq, FtlcTy::I32, raw_lo, ns_lo);
                                let eq_hi = self.emit_binop(BinOp::Eq, FtlcTy::I32, raw_hi, ns_hi);
                                let is_niche = self.emit_binop(BinOp::And, FtlcTy::I32, eq_lo, eq_hi);
                                if abi::layout_is_i128(dst_layout) {
                                    let sel_lo = unsafe {
                                        (self.api.emit_select)(
                                            self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_niche,
                                            self.emit_const(FtlcTy::I64, (nd as u64) as i64),
                                            self.emit_const(FtlcTy::I64, (untagged_d as u64) as i64),
                                        )
                                    };
                                    let sel_hi = unsafe {
                                        (self.api.emit_select)(
                                            self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_niche,
                                            self.emit_const(FtlcTy::I64, ((nd >> 64) as u64) as i64),
                                            self.emit_const(FtlcTy::I64, ((untagged_d >> 64) as u64) as i64),
                                        )
                                    };
                                    return Val::Pair(sel_lo, FtlcTy::I64, sel_hi, FtlcTy::I64);
                                }
                                let nv = self.emit_const(dst_ty, nd as i64);
                                let uv = self.emit_const(dst_ty, untagged_d as i64);
                                let sel = unsafe {
                                    (self.api.emit_select)(self.ftlc_fn, self.cur_bb, dst_ty as u8, is_niche, nv, uv)
                                };
                                return Val::Scalar(sel, dst_ty);
                            }
                            let borrow32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, raw_lo, ns_lo);
                            let borrow = self.coerce_int(borrow32, FtlcTy::I32, FtlcTy::I64, false);
                            let rel_lo = self.emit_binop(BinOp::Sub, FtlcTy::I64, raw_lo, ns_lo);
                            let rel_hi = self.emit_binop(
                                BinOp::Sub,
                                FtlcTy::I64,
                                self.emit_binop(BinOp::Sub, FtlcTy::I64, raw_hi, ns_hi),
                                borrow,
                            );
                            let nc_lo = self.emit_const(FtlcTy::I64, (ncount as u64) as i64);
                            let nc_hi_val = (ncount >> 64) as u64;
                            let is_niche = if nc_hi_val == 0 {
                                let hi_zero = self.emit_binop(BinOp::Eq, FtlcTy::I32, rel_hi, self.emit_const(FtlcTy::I64, 0));
                                let lo_ok = self.emit_binop(BinOp::Ule, FtlcTy::I32, rel_lo, nc_lo);
                                self.emit_binop(BinOp::And, FtlcTy::I32, hi_zero, lo_ok)
                            } else {
                                let nc_hi = self.emit_const(FtlcTy::I64, nc_hi_val as i64);
                                let hi_lt = self.emit_binop(BinOp::Ult, FtlcTy::I32, rel_hi, nc_hi);
                                let hi_eq = self.emit_binop(BinOp::Eq, FtlcTy::I32, rel_hi, nc_hi);
                                let lo_ok = self.emit_binop(BinOp::Ule, FtlcTy::I32, rel_lo, nc_lo);
                                let eq_ok = self.emit_binop(BinOp::And, FtlcTy::I32, hi_eq, lo_ok);
                                self.emit_binop(BinOp::Or, FtlcTy::I32, hi_lt, eq_ok)
                            };
                            let base_v = self.emit_const(FtlcTy::I64, niche_variants.start.as_u32() as i64);
                            let niche_idx = self.emit_binop(BinOp::Add, FtlcTy::I64, rel_lo, base_v);
                            let untagged_v = self.emit_const(FtlcTy::I64, untagged_d as i64);
                            let sel64 = unsafe {
                                (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_niche, niche_idx, untagged_v)
                            };
                            let sel = self.coerce_int(sel64, FtlcTy::I64, dst_ty, false);
                            return Val::Scalar(sel, dst_ty);
                        }
                    }
                }
                let tag_ty = abi::scalar_to_ftlc_ty(*tag);
                let raw_tag = self.emit_load(tag_ty, tag_ty, tag_signed, tag_ptr, ty_byte_size(tag_ty));
                match tag_encoding {
                    TagEncoding::Direct => {
                        let v = self.coerce_int(raw_tag, tag_ty, dst_ty, tag_signed);
                        Val::Scalar(v, dst_ty)
                    }
                    TagEncoding::Niche { untagged_variant, niche_variants, niche_start } => {
                        let ncount = (niche_variants.last.as_u32() - niche_variants.start.as_u32()) as i64;
                        let untagged_d = src
                            .layout
                            .ty
                            .discriminant_for_variant(self.cx.tcx, *untagged_variant)
                            .map(|d| d.val as i64)
                            .unwrap_or(untagged_variant.as_u32() as i64);
                        if ncount == 0 {
                            let nd = src
                                .layout
                                .ty
                                .discriminant_for_variant(self.cx.tcx, niche_variants.start)
                                .map(|d| d.val as i64)
                                .unwrap_or(niche_variants.start.as_u32() as i64);
                            let (cmp_lhs, cmp_ty) = if matches!(tag_ty, FtlcTy::I8 | FtlcTy::I16) {
                                (self.coerce_int(raw_tag, tag_ty, FtlcTy::I32, false), FtlcTy::I32)
                            } else {
                                (raw_tag, tag_ty)
                            };
                            let nstart = self.emit_const(cmp_ty, *niche_start as i64);
                            if nd == 0 && untagged_d == 1 {
                                let ne = self.emit_binop(BinOp::Ne, FtlcTy::I32, cmp_lhs, nstart);
                                let v = self.coerce_int(ne, FtlcTy::I32, dst_ty, false);
                                return Val::Scalar(v, dst_ty);
                            } else if nd == 1 && untagged_d == 0 {
                                let eq = self.emit_binop(BinOp::Eq, FtlcTy::I32, cmp_lhs, nstart);
                                let v = self.coerce_int(eq, FtlcTy::I32, dst_ty, false);
                                return Val::Scalar(v, dst_ty);
                            } else {
                                let is_niche = self.emit_binop(BinOp::Eq, FtlcTy::I32, cmp_lhs, nstart);
                                let nv = self.emit_const(dst_ty, nd);
                                let uv = self.emit_const(dst_ty, untagged_d);
                                let sel = unsafe {
                                    (self.api.emit_select)(self.ftlc_fn, self.cur_bb, dst_ty as u8, is_niche, nv, uv)
                                };
                                return Val::Scalar(sel, dst_ty);
                            }
                        }
                        let raw64 = self.coerce_int(raw_tag, tag_ty, FtlcTy::I64, false);
                        let nstart = self.emit_const(FtlcTy::I64, *niche_start as i64);
                        let raw_sub = self.emit_binop(BinOp::Sub, FtlcTy::I64, raw64, nstart);
                        let tag_bytes = ty_byte_size(tag_ty);
                        let rel = if tag_bytes < 8 {
                            let mask = (1u64 << (tag_bytes * 8)) - 1;
                            self.emit_binop(BinOp::And, FtlcTy::I64, raw_sub, self.emit_const(FtlcTy::I64, mask as i64))
                        } else {
                            raw_sub
                        };
                        let nmax = self.emit_const(FtlcTy::I64, ncount);
                        let is_niche = self.emit_binop(BinOp::Ule, FtlcTy::I32, rel, nmax);
                        let base_v = self.emit_const(FtlcTy::I64, niche_variants.start.as_u32() as i64);
                        let niche_idx = self.emit_binop(BinOp::Add, FtlcTy::I64, rel, base_v);
                        let untagged_v = self.emit_const(FtlcTy::I64, untagged_d);
                        let sel64 = unsafe {
                            (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_niche, niche_idx, untagged_v)
                        };
                        let sel = self.coerce_int(sel64, FtlcTy::I64, dst_ty, false);
                        Val::Scalar(sel, dst_ty)
                    }
                }
            }
        }
    }

    fn lower_binop(
        &mut self,
        op: MirBinOp,
        lv: Val,
        ll: TyAndLayout<'tcx>,
        rv: Val,
        rl: TyAndLayout<'tcx>,
        dst_layout: TyAndLayout<'tcx>,
    ) -> Val {
        if op == MirBinOp::Offset {
            let (lp, _) = self.val_as_scalar(lv, ll);
            let (ri, rt) = self.val_as_scalar(rv, rl);
            let ri64 = self.coerce_int(ri, rt, FtlcTy::I64, ty_is_signed(rl.ty));
            let elem_ty = ll.ty.builtin_deref(true).expect("Offset on non-pointer");
            let elem_sz = self.cx.layout_of(elem_ty).size.bytes() as i64;
            let byte_off = if elem_sz == 1 {
                ri64
            } else {
                let c = self.emit_const(FtlcTy::I64, elem_sz);
                self.emit_binop(BinOp::Mul, FtlcTy::I64, ri64, c)
            };
            let res = self.emit_binop(BinOp::Add, FtlcTy::I64, lp, byte_off);
            return Val::Scalar(res, FtlcTy::I64);
        }

        if let (Val::Pair(la, lta, lb, ltb), Val::Pair(ra, rta, rb, rtb)) = (lv, rv) {
            let c1 = self.emit_binop(BinOp::Eq, FtlcTy::I32, la, self.coerce_int(ra, rta, lta, false));
            let c2 = self.emit_binop(BinOp::Eq, FtlcTy::I32, lb, self.coerce_int(rb, rtb, ltb, false));
            let both = self.emit_binop(BinOp::And, FtlcTy::I32, c1, c2);
            let res = match op {
                MirBinOp::Eq => both,
                MirBinOp::Ne => {
                    let zero = self.emit_const(FtlcTy::I32, 0);
                    self.emit_binop(BinOp::Eq, FtlcTy::I32, both, zero)
                }
                _ => panic!("unsupported fat pointer binop {op:?}"),
            };
            return Val::Scalar(res, FtlcTy::I32);
        }

        let (li_raw, lt) = self.val_as_scalar(lv, ll);
        let (ri_raw, rt) = self.val_as_scalar(rv, rl);
        let is_float = abi::is_float_ty(lt);
        let signed = ty_is_signed(ll.ty);
        let is_narrow = !is_float && matches!(lt, FtlcTy::I8 | FtlcTy::I16);
        let op_ty = if is_narrow { FtlcTy::I32 } else { lt };

        let li = if is_narrow {
            self.coerce_int(li_raw, lt, FtlcTy::I32, signed)
        } else {
            li_raw
        };

        let ri = if is_float {
            ri_raw
        } else if matches!(op, MirBinOp::Shl | MirBinOp::ShlUnchecked | MirBinOp::Shr | MirBinOp::ShrUnchecked) {
            let shift_amt = self.coerce_int(ri_raw, rt, op_ty, false);
            let mask = (ty_byte_size(lt) * 8 - 1) as i64;
            let mc = self.emit_const(op_ty, mask);
            self.emit_binop(BinOp::And, op_ty, shift_amt, mc)
        } else if is_narrow {
            let ri_lt = self.coerce_int(ri_raw, rt, lt, signed);
            self.coerce_int(ri_lt, lt, FtlcTy::I32, signed)
        } else {
            self.coerce_int(ri_raw, rt, lt, signed)
        };

        let is_cmp = matches!(op, MirBinOp::Eq | MirBinOp::Ne | MirBinOp::Lt | MirBinOp::Le | MirBinOp::Gt | MirBinOp::Ge | MirBinOp::Cmp);
        if op == MirBinOp::Cmp {
            let lt_op = if signed { BinOp::Slt } else { BinOp::Ult };
            let gt_op = if signed { BinOp::Sgt } else { BinOp::Ugt };
            let is_gt = self.emit_binop(gt_op, FtlcTy::I32, li, ri);
            let is_lt = self.emit_binop(lt_op, FtlcTy::I32, li, ri);
            let diff = self.emit_binop(BinOp::Sub, FtlcTy::I32, is_gt, is_lt);
            let dty = abi::layout_scalar_ty(dst_layout).unwrap_or(FtlcTy::I8);
            return Val::Scalar(self.coerce_int(diff, FtlcTy::I32, dty, true), dty);
        }

        if is_float && op == MirBinOp::Rem {
            let cname = if op_ty == FtlcTy::F32 { "fmodf" } else { "fmod" };
            let f = self.cx.get_or_declare_extern_c(cname, op_ty, &[op_ty, op_ty]);
            let res = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, op_ty as u8, [li, ri].as_ptr(), 2) };
            return Val::Scalar(res, op_ty);
        }

        let bop = match (op, is_float, signed) {
            (MirBinOp::Add | MirBinOp::AddUnchecked, true, _) => BinOp::FAdd,
            (MirBinOp::Add | MirBinOp::AddUnchecked, false, _) => BinOp::Add,
            (MirBinOp::Sub | MirBinOp::SubUnchecked, true, _) => BinOp::FSub,
            (MirBinOp::Sub | MirBinOp::SubUnchecked, false, _) => BinOp::Sub,
            (MirBinOp::Mul | MirBinOp::MulUnchecked, true, _) => BinOp::FMul,
            (MirBinOp::Mul | MirBinOp::MulUnchecked, false, _) => BinOp::Mul,
            (MirBinOp::Div, true, _) => BinOp::FDiv,
            (MirBinOp::Div, false, true) => BinOp::SDiv,
            (MirBinOp::Div, false, false) => BinOp::UDiv,
            (MirBinOp::Rem, false, true) => BinOp::SRem,
            (MirBinOp::Rem, false, false) => BinOp::URem,
            (MirBinOp::BitXor, false, _) => BinOp::Xor,
            (MirBinOp::BitAnd, false, _) => BinOp::And,
            (MirBinOp::BitOr, false, _) => BinOp::Or,
            (MirBinOp::Shl | MirBinOp::ShlUnchecked, false, _) => BinOp::Shl,
            (MirBinOp::Shr | MirBinOp::ShrUnchecked, false, true) => BinOp::Sar,
            (MirBinOp::Shr | MirBinOp::ShrUnchecked, false, false) => BinOp::Shr,
            (MirBinOp::Eq, true, _) => BinOp::FEq,
            (MirBinOp::Eq, false, _) => BinOp::Eq,
            (MirBinOp::Ne, true, _) => BinOp::FNe,
            (MirBinOp::Ne, false, _) => BinOp::Ne,
            (MirBinOp::Lt, true, _) => BinOp::FLt,
            (MirBinOp::Lt, false, true) => BinOp::Slt,
            (MirBinOp::Lt, false, false) => BinOp::Ult,
            (MirBinOp::Le, true, _) => BinOp::FLe,
            (MirBinOp::Le, false, true) => BinOp::Sle,
            (MirBinOp::Le, false, false) => BinOp::Ule,
            (MirBinOp::Gt, true, _) => BinOp::FGt,
            (MirBinOp::Gt, false, true) => BinOp::Sgt,
            (MirBinOp::Gt, false, false) => BinOp::Ugt,
            (MirBinOp::Ge, true, _) => BinOp::FGe,
            (MirBinOp::Ge, false, true) => BinOp::Sge,
            (MirBinOp::Ge, false, false) => BinOp::Uge,
            other => panic!("unsupported binop {other:?}"),
        };

        if is_cmp {
            let cmp = self.emit_binop(bop, FtlcTy::I32, li, ri);
            Val::Scalar(cmp, FtlcTy::I32)
        } else {
            let res = self.emit_binop(bop, op_ty, li, ri);
            let final_res = if is_narrow {
                self.coerce_int(res, FtlcTy::I32, lt, false)
            } else {
                res
            };
            Val::Scalar(final_res, lt)
        }
    }

    fn lower_cast(
        &mut self,
        kind: CastKind,
        val: Val,
        src: TyAndLayout<'tcx>,
        dst: TyAndLayout<'tcx>,
    ) -> Val {
        if dst.is_zst() {
            return Val::Zst;
        }
        match kind {
            CastKind::IntToInt => {
                let src128 = abi::layout_is_i128(src);
                let dst128 = abi::layout_is_i128(dst);
                if src128 && dst128 {
                    val
                } else if src128 {
                    let (lo, _) = self.val_as_i128(val, src);
                    let dt = abi::layout_scalar_ty(dst).unwrap_or(FtlcTy::I64);
                    Val::Scalar(self.coerce_int(lo, FtlcTy::I64, dt, false), dt)
                } else if dst128 {
                    let (v, vt) = self.val_as_scalar(val, src);
                    let signed = ty_is_signed(src.ty);
                    let lo = self.coerce_int(v, vt, FtlcTy::I64, signed);
                    let hi = if signed {
                        self.emit_binop(BinOp::Sar, FtlcTy::I64, lo, self.emit_const(FtlcTy::I64, 63))
                    } else {
                        self.emit_const(FtlcTy::I64, 0)
                    };
                    Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64)
                } else {
                    let (v, vt) = self.val_as_scalar(val, src);
                    let dt = abi::layout_scalar_ty(dst).unwrap_or(FtlcTy::I64);
                    Val::Scalar(self.coerce_int(v, vt, dt, ty_is_signed(src.ty)), dt)
                }
            }
            CastKind::IntToFloat => {
                let (v, vt) = self.val_as_scalar(val, src);
                let dt = abi::layout_scalar_ty(dst).unwrap();
                let signed = ty_is_signed(src.ty);
                let res = if !signed && matches!(vt, FtlcTy::I8 | FtlcTy::I16 | FtlcTy::I32) {
                    // Unsigned <=32-bit fits losslessly as non-negative i64; zero-extend explicitly
                    // so upper bits are guaranteed 0 and convert with a single signed vcvtsi2s*.
                    let w64 = self.coerce_int(v, vt, FtlcTy::I64, false);
                    self.emit_unop(UnOp::SIToF, dt, w64)
                } else if signed && matches!(vt, FtlcTy::I8 | FtlcTy::I16) {
                    let w32 = self.coerce_int(v, vt, FtlcTy::I32, true);
                    self.emit_unop(UnOp::SIToF, dt, w32)
                } else {
                    self.emit_unop(if signed { UnOp::SIToF } else { UnOp::UIToF }, dt, v)
                };
                Val::Scalar(res, dt)
            }
            CastKind::FloatToInt => {
                let (v, vt) = self.val_as_scalar(val, src);
                let signed = ty_is_signed(dst.ty);
                if abi::layout_is_i128(dst) {
                    let cname = match (vt, signed) {
                        (FtlcTy::F32, true) => "__fixsfti",
                        (FtlcTy::F32, false) => "__fixunssfti",
                        (FtlcTy::F64, true) => "__fixdfti",
                        (FtlcTy::F64, false) => "__fixunsdfti",
                        _ => "__fixdfti",
                    };
                    let f = self.cx.get_or_declare_extern_c(cname, FtlcTy::I64, &[vt]);
                    let lo = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, FtlcTy::I64 as u8, [v].as_ptr(), 1) };
                    let hi = unsafe { (self.api.emit_call_hi)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, lo) };
                    return Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64);
                }
                let dt = abi::layout_scalar_ty(dst).unwrap();
                let bits = ty_byte_size(dt) * 8;
                // Rust FloatToInt `as` is saturating: NaN -> 0, <= min -> min, >= max -> max
                let is_nan = self.emit_binop(BinOp::FNe, FtlcTy::I32, v, v);
                if !signed && bits == 64 {
                    let zero_f = self.emit_fconst(vt, 0.0);
                    let max_f = self.emit_fconst(vt, 18446744073709551616.0); // 2^64
                    let half_f = self.emit_fconst(vt, 9223372036854775808.0); // 2^63
                    let le_zero = self.emit_binop(BinOp::FLe, FtlcTy::I32, v, zero_f);
                    let ge_max = self.emit_binop(BinOp::FGe, FtlcTy::I32, v, max_f);
                    let ge_half = self.emit_binop(BinOp::FGe, FtlcTy::I32, v, half_f);
                    let lo_i = self.emit_unop(UnOp::FToSI, FtlcTy::I64, v);
                    let sub_v = self.emit_binop(BinOp::FSub, vt, v, half_f);
                    let hi_i = self.emit_binop(
                        BinOp::Xor,
                        FtlcTy::I64,
                        self.emit_unop(UnOp::FToSI, FtlcTy::I64, sub_v),
                        self.emit_const(FtlcTy::I64, i64::MIN),
                    );
                    let raw = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge_half, hi_i, lo_i) };
                    let c_max = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge_max, self.emit_const(FtlcTy::I64, -1), raw) };
                    let z_or_nan = self.emit_binop(BinOp::Or, FtlcTy::I32, is_nan, le_zero);
                    let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, z_or_nan, self.emit_const(FtlcTy::I64, 0), c_max) };
                    Val::Scalar(res, FtlcTy::I64)
                } else {
                    let (min_f, max_f, min_i, max_i): (f64, f64, i64, i64) = match (signed, bits) {
                        (true, 8) => (-128.0, 127.0, -128, 127),
                        (false, 8) => (0.0, 255.0, 0, 255),
                        (true, 16) => (-32768.0, 32767.0, -32768, 32767),
                        (false, 16) => (0.0, 65535.0, 0, 65535),
                        (true, 32) => (-2147483648.0, 2147483647.0, i32::MIN as i64, i32::MAX as i64),
                        (false, 32) => (0.0, 4294967295.0, 0, u32::MAX as i64),
                        (true, 64) => (-9223372036854775808.0, 9223372036854775808.0, i64::MIN, i64::MAX),
                        _ => (-2147483648.0, 2147483647.0, i32::MIN as i64, i32::MAX as i64),
                    };
                    let min_fc = self.emit_fconst(vt, min_f);
                    let max_fc = self.emit_fconst(vt, max_f);
                    let le_min = self.emit_binop(BinOp::FLe, FtlcTy::I32, v, min_fc);
                    let ge_max = self.emit_binop(BinOp::FGe, FtlcTy::I32, v, max_fc);
                    let raw64 = self.emit_unop(UnOp::FToSI, FtlcTy::I64, v);
                    let s1 = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge_max, self.emit_const(FtlcTy::I64, max_i), raw64) };
                    let s2 = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, le_min, self.emit_const(FtlcTy::I64, min_i), s1) };
                    let s3 = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_nan, self.emit_const(FtlcTy::I64, 0), s2) };
                    Val::Scalar(self.coerce_int(s3, FtlcTy::I64, dt, signed), dt)
                }
            }
            CastKind::FloatToFloat => {
                let (v, vt) = self.val_as_scalar(val, src);
                let dt = abi::layout_scalar_ty(dst).unwrap();
                if vt == dt {
                    Val::Scalar(v, dt)
                } else if dt == FtlcTy::F64 {
                    Val::Scalar(self.emit_unop(UnOp::FExt, FtlcTy::F64, v), FtlcTy::F64)
                } else {
                    Val::Scalar(self.emit_unop(UnOp::FTrunc, FtlcTy::F32, v), FtlcTy::F32)
                }
            }
            CastKind::PtrToPtr | CastKind::FnPtrToPtr | CastKind::PointerExposeProvenance | CastKind::PointerWithExposedProvenance => {
                match (val, dst.backend_repr) {
                    (Val::Pair(a, ta, b, tb), BackendRepr::ScalarPair { .. }) => Val::Pair(a, ta, b, tb),
                    (Val::Pair(a, ta, _, _), _) => Val::Scalar(a, ta),
                    (Val::Scalar(v, vt), _) => {
                        let dt = abi::layout_scalar_ty(dst).unwrap_or(FtlcTy::I64);
                        Val::Scalar(self.coerce_int(v, vt, dt, false), dt)
                    }
                    _ => val,
                }
            }
            CastKind::Subtype => val,
            CastKind::Transmute | CastKind::BoxDerefTransmute => {
                match (val, src.backend_repr, dst.backend_repr) {
                    (Val::Scalar(v, vt), BackendRepr::Scalar(_), BackendRepr::Scalar(ds)) => {
                        let dt = abi::scalar_to_ftlc_ty(ds);
                        if vt == dt {
                            Val::Scalar(v, dt)
                        } else if abi::is_float_ty(vt) != abi::is_float_ty(dt) {
                            Val::Scalar(self.emit_unop(UnOp::Bitcast, dt, v), dt)
                        } else {
                            Val::Scalar(self.coerce_int(v, vt, dt, false), dt)
                        }
                    }
                    _ => {
                        if let (Some(st), Some(dt)) = (abi::layout_scalar_ty(src), abi::layout_scalar_ty(dst)) {
                            if matches!((st, dt), (FtlcTy::F32, FtlcTy::I32) | (FtlcTy::I32, FtlcTy::F32) | (FtlcTy::F64, FtlcTy::I64) | (FtlcTy::I64, FtlcTy::F64)) {
                                let (vi, _) = self.val_as_scalar(val, src);
                                return Val::Scalar(self.emit_unop(UnOp::Bitcast, dt, vi), dt);
                            }
                        }
                        let p = self.val_as_ptr(val, src);
                        self.load_val_from_ptr(p, dst)
                    }
                }
            }
            CastKind::PointerCoercion(coercion, _) => match coercion {
                PointerCoercion::ReifyFnPointer(_) => {
                    if let ty::FnDef(def_id, args) = src.ty.kind() {
                        let args = args.skip_binder();
                        let inst = Instance::expect_resolve(
                            self.cx.tcx,
                            self.cx.typing_env(),
                            def_id,
                            args,
                            rustc_span::DUMMY_SP,
                        );
                        let f = self.cx.get_or_declare_fn(inst);
                        let g = self.cx.ftlc.add_func_addr_global(f);
                        let p = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g) };
                        Val::Scalar(p, FtlcTy::I64)
                    } else {
                        panic!("ReifyFnPointer on non-FnDef {:?}", src.ty);
                    }
                }
                PointerCoercion::ClosureFnPointer(_) => {
                    if let ty::Closure(def_id, args) = src.ty.kind() {
                        let inst = Instance::resolve_closure(self.cx.tcx, def_id, args, ty::ClosureKind::FnOnce);
                        let f = self.cx.get_or_declare_fn(inst);
                        let g = self.cx.ftlc.add_func_addr_global(f);
                        let p = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g) };
                        Val::Scalar(p, FtlcTy::I64)
                    } else {
                        panic!("ClosureFnPointer on non-Closure {:?}", src.ty);
                    }
                }
                PointerCoercion::MutToConstPointer | PointerCoercion::UnsafeFnPointer | PointerCoercion::ArrayToPointer => val,
                PointerCoercion::Unsize => {
                    let (data_ptr, old_meta) = match val {
                        Val::Pair(d, _, m, _) => (d, Some(m)),
                        _ => (self.val_as_scalar(val, src).0, None),
                    };
                    // Unwrap single-field wrapper structs (Box<T>, NonNull<T>, Unique<T>, etc.) to find pointer coercion
                    let mut sp = src.ty;
                    let mut dp = dst.ty;
                    while sp.builtin_deref(true).is_none() {
                        let s_layout = self.cx.layout_of(sp);
                        let d_layout = self.cx.layout_of(dp);
                        let mut found = None;
                        for idx in 0..s_layout.fields.count() {
                            let sf = s_layout.field(self.cx, idx);
                            let df = d_layout.field(self.cx, idx);
                            if !sf.is_zst() || !df.is_zst() {
                                found = Some((sf.ty, df.ty));
                                break;
                            }
                        }
                        match found {
                            Some((nf_s, nf_d)) => {
                                sp = nf_s;
                                dp = nf_d;
                            }
                            None => break,
                        }
                    }
                    let src_pointee = sp.builtin_deref(true).expect("Unsize on non-pointer");
                    let dst_pointee = dp.builtin_deref(true).expect("Unsize to non-pointer");
                    // Peel outer struct if unsized tail is the last field
                    let mut s_tail = src_pointee;
                    let mut d_tail = dst_pointee;
                    loop {
                        match (s_tail.kind(), d_tail.kind()) {
                            (ty::Array(_, count), ty::Slice(_)) => {
                                let len = count.try_to_target_usize(self.cx.tcx).unwrap() as i64;
                                let len_v = self.emit_const(FtlcTy::I64, len);
                                return Val::Pair(data_ptr, FtlcTy::I64, len_v, FtlcTy::I64);
                            }
                            (ty::Dynamic(..), ty::Dynamic(..)) => {
                                let old_vt = old_meta.expect("dyn-to-dyn upcast without vtable");
                                if let Some(idx) = self.cx.tcx.supertrait_vtable_slot((s_tail, d_tail)) {
                                    let slot = self.emit_ptr_add(old_vt, (idx as i64) * 8);
                                    let new_vt = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, slot, 8);
                                    return Val::Pair(data_ptr, FtlcTy::I64, new_vt, FtlcTy::I64);
                                }
                                return Val::Pair(data_ptr, FtlcTy::I64, old_vt, FtlcTy::I64);
                            }
                            (_, ty::Dynamic(preds, _)) => {
                                let principal = preds
                                    .principal()
                                    .map(|p| self.cx.tcx.instantiate_bound_regions_with_erased(p));
                                let vt_g = self.cx.get_vtable_global(s_tail, principal);
                                let vt_ptr =
                                    unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, vt_g) };
                                return Val::Pair(data_ptr, FtlcTy::I64, vt_ptr, FtlcTy::I64);
                            }
                            (ty::Adt(..), ty::Adt(..)) => {
                                let sl = self.cx.layout_of(s_tail);
                                let dl = self.cx.layout_of(d_tail);
                                let last = sl.fields.count() - 1;
                                s_tail = sl.field(self.cx, last).ty;
                                d_tail = dl.field(self.cx, last).ty;
                            }
                            _ => panic!("unsupported Unsize coercion {src_pointee:?} -> {dst_pointee:?}"),
                        }
                    }
                }
            },
        }
    }

    fn lower_terminator(&mut self, term: &mir::Terminator<'tcx>) {
        match &term.kind {
            TerminatorKind::Goto { target, .. } => {
                let t = self.bb_map[target.as_usize()];
                unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, t) };
            }
            TerminatorKind::SwitchInt { discr, targets } => {
                if let Some(val) = self.cx.eval_const_int_operand(self.instance, discr) {
                    let tbb = self.bb_map[targets.target_for_value(val).as_usize()];
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                    return;
                }
                let (v, l) = self.lower_operand(discr);
                let otherwise_mir = targets.otherwise();
                let otherwise = self.bb_map[otherwise_mir.as_usize()];
                let pairs: Vec<(u128, BasicBlock)> = targets.iter().collect();
                if abi::layout_is_i128(l) {
                    let (dlo, dhi) = self.val_as_i128(v, l);
                    for (val, tgt) in pairs {
                        let tbb = self.bb_map[tgt.as_usize()];
                        let c_lo = self.emit_const(FtlcTy::I64, (val as u64) as i64);
                        let c_hi = self.emit_const(FtlcTy::I64, ((val >> 64) as u64) as i64);
                        let eq_lo = self.emit_binop(BinOp::Eq, FtlcTy::I32, dlo, c_lo);
                        let eq_hi = self.emit_binop(BinOp::Eq, FtlcTy::I32, dhi, c_hi);
                        let eq = self.emit_binop(BinOp::And, FtlcTy::I32, eq_lo, eq_hi);
                        let next_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, eq, tbb, next_bb) };
                        self.cur_bb = next_bb;
                    }
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, otherwise) };
                    return;
                }
                let (vi, vt) = self.val_as_scalar(v, l);
                let otherwise_is_unreachable = {
                    let ob = &self.mir.basic_blocks[otherwise_mir];
                    ob.statements.is_empty() && matches!(ob.terminator.kind, TerminatorKind::Unreachable)
                };
                if pairs.len() == 1 {
                    let (val, tgt) = pairs[0];
                    let tbb = self.bb_map[tgt.as_usize()];
                    if l.ty.is_bool() && (val == 0 || val == 1) {
                        let cond = self.coerce_int(vi, vt, FtlcTy::I32, false);
                        if val == 0 {
                            unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond, otherwise, tbb) };
                        } else {
                            unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond, tbb, otherwise) };
                        }
                    } else {
                        let (sv, st) = if matches!(vt, FtlcTy::I8 | FtlcTy::I16) {
                            (self.coerce_int(vi, vt, FtlcTy::I32, false), FtlcTy::I32)
                        } else {
                            (vi, vt)
                        };
                        let c = self.emit_const(st, val as i64);
                        let eq = self.emit_binop(BinOp::Eq, FtlcTy::I32, sv, c);
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, eq, tbb, otherwise) };
                    }
                } else if pairs.len() == 2 && otherwise_is_unreachable {
                    let (v0, b0) = pairs[0];
                    let (v1, b1) = pairs[1];
                    let bb0 = self.bb_map[b0.as_usize()];
                    let bb1 = self.bb_map[b1.as_usize()];
                    if (v0 == 0 && v1 == 1) || (v0 == 1 && v1 == 0) {
                        let (bb_zero, bb_one) = if v0 == 0 { (bb0, bb1) } else { (bb1, bb0) };
                        let cond = self.coerce_int(vi, vt, FtlcTy::I32, false);
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond, bb_one, bb_zero) };
                    } else {
                        let (sv, st) = if matches!(vt, FtlcTy::I8 | FtlcTy::I16) {
                            (self.coerce_int(vi, vt, FtlcTy::I32, false), FtlcTy::I32)
                        } else {
                            (vi, vt)
                        };
                        let c = self.emit_const(st, v0 as i64);
                        let eq = self.emit_binop(BinOp::Eq, FtlcTy::I32, sv, c);
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, eq, bb0, bb1) };
                    }
                } else {
                    let scrut = if ty_byte_size(vt) < 4 {
                        self.coerce_int(vi, vt, FtlcTy::I32, false)
                    } else {
                        vi
                    };
                    let vals: Vec<u64> = pairs.iter().map(|(val, _)| *val as u64).collect();
                    let bbs: Vec<*mut FtlcBlock> = pairs.iter().map(|(_, bb)| self.bb_map[bb.as_usize()]).collect();
                    unsafe {
                        (self.api.emit_switch)(
                            self.ftlc_fn,
                            self.cur_bb,
                            scrut,
                            otherwise,
                            vals.as_ptr(),
                            bbs.as_ptr(),
                            vals.len(),
                        );
                    }
                }
            }
            TerminatorKind::Return => {
                let ret_layout = self.local_layouts[0];
                match self.fn_abi.ret {
                    RetAbi::Void | RetAbi::Indirect => unsafe {
                        (self.api.emit_ret_void)(self.ftlc_fn, self.cur_bb);
                    },
                    RetAbi::Direct(rt) => {
                        let slot = self.local_slots[0].unwrap();
                        let r = if abi::is_float_ty(rt) && !matches!(ret_layout.backend_repr, BackendRepr::Scalar(_)) {
                            self.emit_load(rt, rt, false, slot, ret_layout.align.bytes().max(1) as u32)
                        } else {
                            let v = self.load_val_from_ptr(slot, ret_layout);
                            let (vi, vt) = self.val_as_scalar(v, ret_layout);
                            self.coerce_abi_scalar(vi, vt, rt)
                        };
                        unsafe { (self.api.emit_ret)(self.ftlc_fn, self.cur_bb, r) };
                    }
                    RetAbi::Pair(ta, tb) => {
                        let slot = self.local_slots[0].unwrap();
                        let (a, b) = self.load_abi_pair_from_ptr(slot, ret_layout, ta, tb);
                        unsafe { (self.api.emit_ret2)(self.ftlc_fn, self.cur_bb, a, b) };
                    }
                    RetAbi::Multi(ts, count) => {
                        let slot = self.local_slots[0].unwrap();
                        let base_align = ret_layout.align.bytes().max(1) as u32;
                        let mut vals = Vec::with_capacity(count as usize);
                        let mut off = 0i64;
                        for k in 0..(count as usize) {
                            let t = ts[k];
                            let sz = ty_byte_size(t);
                            let ep = self.emit_ptr_add(slot, off);
                            vals.push(self.emit_load(t, t, false, ep, base_align.min(sz)));
                            off += sz as i64;
                        }
                        unsafe { (self.api.emit_ret_multi)(self.ftlc_fn, self.cur_bb, vals.as_ptr(), vals.len()) };
                    }
                }
            }
            TerminatorKind::Assert { cond, expected, target, msg, unwind } => {
                let ok_bb = self.bb_map[target.as_usize()];
                if self.cx.is_elided_overflow_assert(msg.as_ref()) {
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, ok_bb) };
                    return;
                }
                if let Some(val) = self.cx.eval_const_int_operand(self.instance, cond) {
                    if (val != 0) == *expected {
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, ok_bb) };
                        return;
                    }
                }
                let (v, l) = self.lower_operand(cond);
                let (vi, vt) = self.val_as_scalar(v, l);
                let cond32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                if self.cx.unwind_enabled {
                    let fail_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                    unsafe { (self.api.block_set_cold)(fail_bb, 1) };
                    if *expected {
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond32, ok_bb, fail_bb) };
                    } else {
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond32, fail_bb, ok_bb) };
                    }
                    let saved = self.cur_bb;
                    self.cur_bb = fail_bb;
                    self.lower_assert_panic_call(msg.as_ref(), *unwind, term.source_info.span);
                    self.cur_bb = saved;
                    return;
                }
                let trap_bb = match self.shared_trap_bb {
                    Some(tb) => tb,
                    None => {
                        let tb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        unsafe { (self.api.block_set_cold)(tb, 1) };
                        let saved = self.cur_bb;
                        self.cur_bb = tb;
                        let abort_fn = self.cx.get_abort_fn();
                        unsafe {
                            (self.api.emit_call)(self.ftlc_fn, self.cur_bb, abort_fn, FtlcTy::None as u8, std::ptr::null(), 0);
                            (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb);
                        }
                        self.cur_bb = saved;
                        self.shared_trap_bb = Some(tb);
                        tb
                    }
                };
                if *expected {
                    unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond32, ok_bb, trap_bb) };
                } else {
                    unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cond32, trap_bb, ok_bb) };
                }
            }
            TerminatorKind::Call { func, args, destination, target, unwind, fn_span, .. } => {
                self.lower_call(func, args, *destination, *target, *unwind, *fn_span);
            }
            TerminatorKind::Drop { place, target, unwind, .. } => {
                let pr = self.lower_place(*place);
                let tbb = self.bb_map[target.as_usize()];
                let drop_inst = Instance::resolve_drop_glue(self.cx.tcx, pr.layout.ty);
                if !matches!(drop_inst.def, InstanceKind::Shim(ty::ShimKind::DropGlue(_, None))) {
                    if let ty::Dynamic(_, _) = pr.layout.ty.kind() {
                        let vtable_ptr = pr.extra.expect("dyn Drop without vtable");
                        let drop_fn_ptr = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, vtable_ptr, 8);
                        let zero = self.emit_const(FtlcTy::I64, 0);
                        let is_nonnull = self.emit_binop(BinOp::Ne, FtlcTy::I32, drop_fn_ptr, zero);
                        let call_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, is_nonnull, call_bb, tbb) };
                        let saved = self.cur_bb;
                        self.cur_bb = call_bb;
                        let ci = unsafe {
                            (self.api.emit_call_indirect)(
                                self.cx.ftlc.raw(),
                                self.ftlc_fn,
                                self.cur_bb,
                                FtlcTy::None as u8,
                                drop_fn_ptr,
                                [pr.ptr].as_ptr(),
                                1,
                            )
                        };
                        self.emit_invoke_edge(ci, tbb, *unwind);
                        self.cur_bb = saved;
                        return;
                    } else {
                        let callee = self.cx.get_or_declare_fn(drop_inst);
                        let mut cargs = vec![pr.ptr];
                        if let Some(m) = pr.extra {
                            cargs.push(m);
                        }
                        let ci = unsafe {
                            (self.api.emit_call)(
                                self.ftlc_fn,
                                self.cur_bb,
                                callee,
                                FtlcTy::None as u8,
                                cargs.as_ptr(),
                                cargs.len(),
                            )
                        };
                        self.emit_invoke_edge(ci, tbb, *unwind);
                        return;
                    }
                }
                unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
            }
            TerminatorKind::InlineAsm { template, operands, targets, .. } => {
                let tmpl_text: String = template
                    .iter()
                    .filter_map(|p| match p {
                        rustc_ast::InlineAsmTemplatePiece::String(s) => Some(&**s),
                        _ => None,
                    })
                    .collect();
                let trimmed = tmpl_text.trim();
                let is_empty_or_comment = trimmed.is_empty()
                    || trimmed.lines().all(|l| {
                        let t = l.trim();
                        t.is_empty() || t.starts_with('#') || t.starts_with("//") || t.starts_with("/*")
                    });
                let is_pause_or_nop = matches!(trimmed, "pause" | "nop" | "rep; nop" | "rep nop" | "yield");
                let is_a64_barrier = self.cx.is_aarch64
                    && (trimmed.starts_with("dmb ") || trimmed.starts_with("dsb ") || trimmed.starts_with("isb"));
                if is_empty_or_comment {
                    // Compiler barrier / black_box-style asm!("", inout(reg) x)
                    for op in operands.iter() {
                        if let mir::InlineAsmOperand::InOut { in_value, out_place: Some(dst_p), .. } = op {
                            let (v, _) = self.lower_operand(in_value);
                            let dst = self.lower_place(*dst_p);
                            self.store_val_to_ptr(dst.ptr, dst.layout, v);
                        } else if let mir::InlineAsmOperand::Out { place: Some(_), .. } = op {
                            panic!("unsupported InlineAsm with Out operand in FTLC backend: `{trimmed}`");
                        }
                    }
                } else if is_a64_barrier {
                    unsafe {
                        (self.api.emit_atomic)(
                            self.ftlc_fn,
                            self.cur_bb,
                            ftlc_sys::AtomicOp::Fence as u8,
                            0,
                            FtlcTy::None as u8,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        );
                    }
                } else if is_pause_or_nop {
                    unsafe {
                        (self.api.emit_atomic)(
                            self.ftlc_fn,
                            self.cur_bb,
                            ftlc_sys::AtomicOp::Pause as u8,
                            0,
                            FtlcTy::None as u8,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        );
                    }
                } else if trimmed.starts_with("sqrtss") || trimmed.starts_with("sqrtsd") {
                    if let Some(mir::InlineAsmOperand::InOut { in_value, out_place: Some(dst_p), .. }) = operands.first() {
                        let (v, l) = self.lower_operand(in_value);
                        let (vi, vt) = self.val_as_scalar(v, l);
                        let res = self.emit_unop(UnOp::FSqrt, vt, vi);
                        let dst = self.lower_place(*dst_p);
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                    } else {
                        panic!("unsupported sqrt InlineAsm operands: `{trimmed}`");
                    }
                } else if trimmed.starts_with("vfmadd213s") || trimmed.starts_with("vfmaddsd") || trimmed.starts_with("vfmaddss") {
                    if operands.len() >= 3 {
                        if let (
                            mir::InlineAsmOperand::InOut { in_value: xv, out_place: Some(dst_p), .. },
                            mir::InlineAsmOperand::In { value: yv, .. },
                            mir::InlineAsmOperand::In { value: zv, .. },
                        ) = (&operands[0], &operands[1], &operands[2])
                        {
                            let (x, xl) = self.lower_operand(xv);
                            let (y, yl) = self.lower_operand(yv);
                            let (z, zl) = self.lower_operand(zv);
                            let (xi, ft) = self.val_as_scalar(x, xl);
                            let (yi, _) = self.val_as_scalar(y, yl);
                            let (zi, _) = self.val_as_scalar(z, zl);
                            let cname = if ft == FtlcTy::F32 { "fmaf" } else { "fma" };
                            let f = self.cx.get_or_declare_extern_c(cname, ft, &[ft, ft, ft]);
                            let res = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, ft as u8, [xi, yi, zi].as_ptr(), 3) };
                            let dst = self.lower_place(*dst_p);
                            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, ft));
                        } else {
                            panic!("unsupported vfmadd InlineAsm operands: `{trimmed}`");
                        }
                    } else {
                        panic!("unsupported vfmadd InlineAsm arity: `{trimmed}`");
                    }
                } else if trimmed.contains("cpuid") {
                    // Lower x86_64 `cpuid` (used by core_arch::__cpuid / __cpuid_count / cpufeatures / libm)
                    // returning exact ISA feature bits matching `-C target-cpu` (`has_avx2`).
                    let mut leaf_val: Option<*mut FtlcInst> = None;
                    let mut sub_val: Option<*mut FtlcInst> = None;
                    let mut out_eax: Option<Place<'tcx>> = None;
                    let mut out_ebx: Option<Place<'tcx>> = None;
                    let mut out_ecx: Option<Place<'tcx>> = None;
                    let mut out_edx: Option<Place<'tcx>> = None;
                    for op in operands.iter() {
                        match op {
                            mir::InlineAsmOperand::InOut { reg, in_value, out_place, .. } => {
                                let rname = format!("{reg:?}");
                                let (v, l) = self.lower_operand(in_value);
                                let (vi, vt) = self.val_as_scalar(v, l);
                                let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                                if rname.contains("ax") || rname.contains("Ax") {
                                    leaf_val = Some(v32);
                                    out_eax = *out_place;
                                } else if rname.contains("cx") || rname.contains("Cx") {
                                    sub_val = Some(v32);
                                    out_ecx = *out_place;
                                } else if rname.contains("dx") || rname.contains("Dx") {
                                    out_edx = *out_place;
                                } else {
                                    out_ebx = *out_place;
                                }
                            }
                            mir::InlineAsmOperand::Out { reg, place, .. } => {
                                let rname = format!("{reg:?}");
                                if rname.contains("ax") || rname.contains("Ax") {
                                    out_eax = *place;
                                } else if rname.contains("cx") || rname.contains("Cx") {
                                    out_ecx = *place;
                                } else if rname.contains("dx") || rname.contains("Dx") {
                                    out_edx = *place;
                                } else {
                                    out_ebx = *place;
                                }
                            }
                            mir::InlineAsmOperand::In { reg, value } => {
                                let rname = format!("{reg:?}");
                                let (v, l) = self.lower_operand(value);
                                let (vi, vt) = self.val_as_scalar(v, l);
                                let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                                if rname.contains("ax") || rname.contains("Ax") {
                                    leaf_val = Some(v32);
                                } else if rname.contains("cx") || rname.contains("Cx") {
                                    sub_val = Some(v32);
                                }
                            }
                            _ => {}
                        }
                    }
                    let leaf = leaf_val.unwrap_or_else(|| self.emit_const(FtlcTy::I32, 0));
                    let sub = sub_val.unwrap_or_else(|| self.emit_const(FtlcTy::I32, 0));
                    let c0 = self.emit_const(FtlcTy::I32, 0);
                    let is_l0 = self.emit_binop(BinOp::Eq, FtlcTy::I32, leaf, c0);
                    let is_l1 = self.emit_binop(BinOp::Eq, FtlcTy::I32, leaf, self.emit_const(FtlcTy::I32, 1));
                    let is_l7 = self.emit_binop(
                        BinOp::And,
                        FtlcTy::I32,
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, leaf, self.emit_const(FtlcTy::I32, 7)),
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, sub, c0),
                    );
                    let is_ext0 = self.emit_binop(BinOp::Eq, FtlcTy::I32, leaf, self.emit_const(FtlcTy::I32, 0x8000_0000u32 as i32 as i64));
                    let is_ext1 = self.emit_binop(BinOp::Eq, FtlcTy::I32, leaf, self.emit_const(FtlcTy::I32, 0x8000_0001u32 as i32 as i64));
                    let l1_ecx: i64 = if self.cx.has_avx2 {
                        (1 << 0) | (1 << 1) | (1 << 9) | (1 << 12) | (1 << 19) | (1 << 20) | (1 << 23) | (1 << 27) | (1 << 28)
                    } else {
                        0
                    };
                    let l1_edx: i64 = (1 << 25) | (1 << 26); // SSE + SSE2
                    let l7_ebx: i64 = if self.cx.has_avx2 { (1 << 3) | (1 << 5) | (1 << 8) } else { 0 };
                    let ext1_ecx: i64 = if self.cx.has_avx2 { 1 << 5 } else { 0 };
                    let r_eax = unsafe {
                        let a = (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_l0, self.emit_const(FtlcTy::I32, 7), c0);
                        (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_ext0, self.emit_const(FtlcTy::I32, 0x8000_0001u32 as i32 as i64), a)
                    };
                    let r_ebx = unsafe {
                        (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_l7, self.emit_const(FtlcTy::I32, l7_ebx), c0)
                    };
                    let r_ecx = unsafe {
                        let a = (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_l1, self.emit_const(FtlcTy::I32, l1_ecx), c0);
                        (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_ext1, self.emit_const(FtlcTy::I32, ext1_ecx), a)
                    };
                    let r_edx = unsafe {
                        (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_l1, self.emit_const(FtlcTy::I32, l1_edx), c0)
                    };
                    for (pl_opt, val) in [(out_eax, r_eax), (out_ebx, r_ebx), (out_ecx, r_ecx), (out_edx, r_edx)] {
                        if let Some(pl) = pl_opt {
                            let d = self.lower_place(pl);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(val, FtlcTy::I32));
                        }
                    }
                } else if !self.cx.is_aarch64 && trimmed == "xgetbv" {
                    // Lower x86_64 `xgetbv` (used by neo_frizbee / cpuid runtime detection),
                    // matching `llvm.x86.xgetbv`: report X87+SSE+AVX (0x7) on AVX2 targets and
                    // X87 (0x1) baseline, keeping AVX-512 OS state bit cleared.
                    let mut ecx_val: Option<*mut FtlcInst> = None;
                    let mut out_eax: Option<Place<'tcx>> = None;
                    let mut out_edx: Option<Place<'tcx>> = None;
                    for op in operands.iter() {
                        match op {
                            mir::InlineAsmOperand::In { reg, value } => {
                                let rname = format!("{reg:?}").to_ascii_lowercase();
                                let (v, l) = self.lower_operand(value);
                                let (vi, vt) = self.val_as_scalar(v, l);
                                let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                                if rname.contains("cx") {
                                    ecx_val = Some(v32);
                                }
                            }
                            mir::InlineAsmOperand::Out { reg, place, .. } => {
                                let rname = format!("{reg:?}").to_ascii_lowercase();
                                if rname.contains("ax") {
                                    out_eax = *place;
                                } else if rname.contains("dx") {
                                    out_edx = *place;
                                }
                            }
                            mir::InlineAsmOperand::InOut { reg, in_value, out_place, .. } => {
                                let rname = format!("{reg:?}").to_ascii_lowercase();
                                let (v, l) = self.lower_operand(in_value);
                                let (vi, vt) = self.val_as_scalar(v, l);
                                let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                                if rname.contains("cx") {
                                    ecx_val = Some(v32);
                                }
                                if rname.contains("ax") {
                                    out_eax = *out_place;
                                } else if rname.contains("dx") {
                                    out_edx = *out_place;
                                }
                            }
                            _ => {}
                        }
                    }
                    let c0 = self.emit_const(FtlcTy::I32, 0);
                    let xcr0_lo = self.emit_const(FtlcTy::I32, if self.cx.has_avx2 { 0x7 } else { 0x1 });
                    let lo = if let Some(cx) = ecx_val {
                        let is_xcr0 = self.emit_binop(BinOp::Eq, FtlcTy::I32, cx, c0);
                        unsafe {
                            (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, is_xcr0, xcr0_lo, c0)
                        }
                    } else {
                        xcr0_lo
                    };
                    if let Some(pl) = out_eax {
                        let d = self.lower_place(pl);
                        let dt = abi::layout_scalar_ty(d.layout).unwrap_or(FtlcTy::I32);
                        let c = self.coerce_int(lo, FtlcTy::I32, dt, false);
                        self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(c, dt));
                    }
                    if let Some(pl) = out_edx {
                        let d = self.lower_place(pl);
                        let dt = abi::layout_scalar_ty(d.layout).unwrap_or(FtlcTy::I32);
                        let z = self.coerce_int(c0, FtlcTy::I32, dt, false);
                        self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(z, dt));
                    }
                } else if matches!(
                    trimmed.split_whitespace().next().unwrap_or(""),
                    "vpcmpeqb" | "pcmpeqb" | "vpand" | "pand" | "vpor" | "por" | "vpxor" | "pxor"
                ) {
                    let mnem = trimmed.split_whitespace().next().unwrap_or("");
                    let bop = match mnem {
                        "vpcmpeqb" | "pcmpeqb" => BinOp::Eq,
                        "vpand" | "pand" => BinOp::And,
                        "vpor" | "por" => BinOp::Or,
                        _ => BinOp::Xor,
                    };
                    let (dst_p, a_op, b_op) = match operands.as_ref() {
                        [mir::InlineAsmOperand::Out { place: Some(dp), .. }, mir::InlineAsmOperand::In { value: a, .. }, mir::InlineAsmOperand::In { value: b, .. }] => {
                            (*dp, a, b)
                        }
                        [mir::InlineAsmOperand::InOut { in_value: a, out_place: Some(dp), .. }, mir::InlineAsmOperand::In { value: b, .. }] => {
                            (*dp, a, b)
                        }
                        _ => panic!("unsupported vector InlineAsm operands: `{trimmed}`"),
                    };
                    let (av, al) = self.lower_operand(a_op);
                    let (bv, bl) = self.lower_operand(b_op);
                    let (a, vty) = self.val_as_vec(av, al);
                    let (b, _) = self.val_as_vec(bv, bl);
                    let res = unsafe {
                        (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, FtlcTy::I8 as u8, a, b)
                    };
                    let dst = self.lower_place(dst_p);
                    self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                } else if matches!(trimmed.split_whitespace().next().unwrap_or(""), "vpmovmskb" | "pmovmskb") {
                    if let [mir::InlineAsmOperand::Out { place: Some(dp), .. }, mir::InlineAsmOperand::In { value: a_op, .. }] = operands.as_ref() {
                        let (av, al) = self.lower_operand(a_op);
                        let (a, _) = self.val_as_vec(av, al);
                        let mask = unsafe {
                            (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, 0, a)
                        };
                        let dst = self.lower_place(*dp);
                        let dt = abi::layout_scalar_ty(dst.layout).unwrap_or(FtlcTy::I32);
                        let c = self.coerce_int(mask, FtlcTy::I32, dt, false);
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(c, dt));
                    } else {
                        panic!("unsupported pmovmskb InlineAsm operands: `{trimmed}`");
                    }
                } else if trimmed == "syscall" || trimmed.starts_with("syscall\n") || trimmed.starts_with("syscall ") {
                    let mut slots: [Option<*mut FtlcInst>; 7] = [None; 7];
                    let mut out_rax: Option<Place<'tcx>> = None;
                    let map_reg = |rname: &str| -> Option<usize> {
                        let r = rname.to_ascii_lowercase();
                        if r.contains("ax") { Some(0) }
                        else if r.contains("di") { Some(1) }
                        else if r.contains("si") { Some(2) }
                        else if r.contains("dx") { Some(3) }
                        else if r.contains("r10") { Some(4) }
                        else if r.contains("r8") { Some(5) }
                        else if r.contains("r9") { Some(6) }
                        else { None }
                    };
                    for op in operands.iter() {
                        match op {
                            mir::InlineAsmOperand::In { reg, value } => {
                                if let Some(idx) = map_reg(&format!("{reg:?}")) {
                                    let (v, l) = self.lower_operand(value);
                                    let (vi, vt) = self.val_as_scalar(v, l);
                                    slots[idx] = Some(self.coerce_int(vi, vt, FtlcTy::I64, false));
                                }
                            }
                            mir::InlineAsmOperand::InOut { reg, in_value, out_place, .. } => {
                                if let Some(idx) = map_reg(&format!("{reg:?}")) {
                                    let (v, l) = self.lower_operand(in_value);
                                    let (vi, vt) = self.val_as_scalar(v, l);
                                    slots[idx] = Some(self.coerce_int(vi, vt, FtlcTy::I64, false));
                                    if idx == 0 {
                                        out_rax = *out_place;
                                    }
                                }
                            }
                            mir::InlineAsmOperand::Out { reg, place, .. } => {
                                if map_reg(&format!("{reg:?}")) == Some(0) {
                                    out_rax = *place;
                                }
                            }
                            _ => {}
                        }
                    }
                    let mut n_ops = 1usize;
                    for i in 0..7 {
                        if slots[i].is_some() {
                            n_ops = i + 1;
                        }
                    }
                    let mut sc_args = Vec::with_capacity(n_ops);
                    for i in 0..n_ops {
                        sc_args.push(slots[i].unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0)));
                    }
                    let res = unsafe {
                        (self.api.emit_syscall)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, sc_args.as_ptr(), sc_args.len())
                    };
                    if let Some(pl) = out_rax {
                        let d = self.lower_place(pl);
                        let dt = abi::layout_scalar_ty(d.layout).unwrap_or(FtlcTy::I64);
                        let c = self.coerce_int(res, FtlcTy::I64, dt, false);
                        self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(c, dt));
                    }
                } else if trimmed.starts_with("vmovdqa") || trimmed.starts_with("movdqa") {
                    let mut out_pl: Option<Place<'tcx>> = None;
                    let mut ptr_val: Option<*mut FtlcInst> = None;
                    let mut vec_val: Option<*mut FtlcInst> = None;
                    for op in operands.iter() {
                        match op {
                            mir::InlineAsmOperand::Out { place: Some(dp), .. } => {
                                out_pl = Some(*dp);
                            }
                            mir::InlineAsmOperand::In { value, .. } => {
                                let (v, l) = self.lower_operand(value);
                                if l.size.bytes() == 16 {
                                    let (vv, _) = self.val_as_vec(v, l);
                                    vec_val = Some(vv);
                                } else {
                                    let (pv, pt) = self.val_as_scalar(v, l);
                                    ptr_val = Some(self.coerce_int(pv, pt, FtlcTy::I64, false));
                                }
                            }
                            _ => {}
                        }
                    }
                    let p = ptr_val.expect("vmovdqa asm without pointer operand");
                    if let Some(dp) = out_pl {
                        let v = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, p, 16);
                        let dst = self.lower_place(dp);
                        self.emit_store(FtlcTy::V128, dst.ptr, v, dst.layout.align.bytes().max(1) as u32);
                    } else if let Some(vv) = vec_val {
                        self.emit_store(FtlcTy::V128, p, vv, 16);
                        if trimmed.contains("lock") {
                            unsafe {
                                (self.api.emit_atomic)(
                                    self.ftlc_fn, self.cur_bb, ftlc_sys::AtomicOp::Fence as u8, 0,
                                    FtlcTy::None as u8, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
                                );
                            }
                        }
                    }
                } else if trimmed.contains("cmpxchg16b") {
                    let mut dst_ptr: Option<*mut FtlcInst> = None;
                    let mut old_lo: Option<*mut FtlcInst> = None;
                    let mut old_hi: Option<*mut FtlcInst> = None;
                    let mut new_lo: Option<*mut FtlcInst> = None;
                    let mut new_hi: Option<*mut FtlcInst> = None;
                    let mut out_ax: Option<Place<'tcx>> = None;
                    let mut out_dx: Option<Place<'tcx>> = None;
                    let mut out_cl: Option<Place<'tcx>> = None;
                    for op in operands.iter() {
                        match op {
                            mir::InlineAsmOperand::InOut { reg, in_value, out_place, .. } => {
                                let r = format!("{reg:?}").to_ascii_lowercase();
                                let (v, l) = self.lower_operand(in_value);
                                let (vi, vt) = self.val_as_scalar(v, l);
                                let v64 = self.coerce_int(vi, vt, FtlcTy::I64, false);
                                if r.contains("ax") {
                                    old_lo = Some(v64);
                                    out_ax = *out_place;
                                } else if r.contains("dx") {
                                    old_hi = Some(v64);
                                    out_dx = *out_place;
                                } else if r.contains("r8") || r.contains("bx") || r.contains("di") {
                                    new_lo = Some(v64);
                                }
                            }
                            mir::InlineAsmOperand::In { reg, value } => {
                                let r = format!("{reg:?}").to_ascii_lowercase();
                                let (v, l) = self.lower_operand(value);
                                let (vi, vt) = self.val_as_scalar(v, l);
                                let v64 = self.coerce_int(vi, vt, FtlcTy::I64, false);
                                if r.contains("si") || r.contains("r11") || (r.contains("di") && dst_ptr.is_none()) {
                                    dst_ptr = Some(v64);
                                } else if r.contains("cx") || r.contains("r9") {
                                    new_hi = Some(v64);
                                } else if r.contains("r8") || r.contains("bx") {
                                    new_lo = Some(v64);
                                }
                            }
                            mir::InlineAsmOperand::Out { reg, place, .. } => {
                                let r = format!("{reg:?}").to_ascii_lowercase();
                                if r.contains("ax") {
                                    out_ax = *place;
                                } else if r.contains("dx") {
                                    out_dx = *place;
                                } else if r.contains("cx") || r.contains("cl") {
                                    out_cl = *place;
                                }
                            }
                            _ => {}
                        }
                    }
                    let dst = dst_ptr.expect("cmpxchg16b without dst pointer");
                    let exp_slot = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, 16, 16) };
                    let des_slot = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, 16, 16) };
                    if !trimmed.contains("jne") {
                        let olo = old_lo.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                        let ohi = old_hi.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                        let nlo = new_lo.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                        let nhi = new_hi.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                        self.emit_store(FtlcTy::I64, exp_slot, olo, 8);
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(exp_slot, 8), ohi, 8);
                        self.emit_store(FtlcTy::I64, des_slot, nlo, 8);
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(des_slot, 8), nhi, 8);
                        let ok = unsafe {
                            (self.api.emit_atomic)(
                                self.ftlc_fn, self.cur_bb, ftlc_sys::AtomicOp::Cas16 as u8, 16,
                                FtlcTy::I64 as u8, dst, des_slot, exp_slot,
                            )
                        };
                        let plo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, exp_slot, 8);
                        let phi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(exp_slot, 8), 8);
                        if let Some(pl) = out_ax {
                            let d = self.lower_place(pl);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(plo, FtlcTy::I64));
                        }
                        if let Some(pl) = out_dx {
                            let d = self.lower_place(pl);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(phi, FtlcTy::I64));
                        }
                        if let Some(pl) = out_cl {
                            let d = self.lower_place(pl);
                            let flag = if trimmed.contains("setne") {
                                self.emit_binop(BinOp::Xor, FtlcTy::I64, ok, self.emit_const(FtlcTy::I64, 1))
                            } else {
                                ok
                            };
                            let dt = abi::layout_scalar_ty(d.layout).unwrap_or(FtlcTy::I8);
                            let fc = self.coerce_int(flag, FtlcTy::I64, dt, false);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(fc, dt));
                        }
                    } else {
                        // CAS-loop 128-bit atomic RMW (portable-atomic swap/add/sub/and/or/xor/not/neg/min/max)
                        let init_lo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, dst, 8);
                        let init_hi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(dst, 8), 8);
                        self.emit_store(FtlcTy::I64, exp_slot, init_lo, 8);
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(exp_slot, 8), init_hi, 8);
                        let loop_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        let done_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, loop_bb) };
                        self.cur_bb = loop_bb;
                        let cur_lo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, exp_slot, 8);
                        let cur_hi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(exp_slot, 8), 8);
                        let vlo = new_lo.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                        let vhi = new_hi.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                        let (dlo, dhi) = if trimmed.contains("adc ") && trimmed.contains("add ") {
                            let lo = self.emit_binop(BinOp::Add, FtlcTy::I64, cur_lo, vlo);
                            let c32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, lo, cur_lo);
                            let c64 = self.coerce_int(c32, FtlcTy::I32, FtlcTy::I64, false);
                            let hi = self.emit_binop(BinOp::Add, FtlcTy::I64, self.emit_binop(BinOp::Add, FtlcTy::I64, cur_hi, vhi), c64);
                            (lo, hi)
                        } else if trimmed.contains("sbb ") && trimmed.contains("sub ") {
                            let lo = self.emit_binop(BinOp::Sub, FtlcTy::I64, cur_lo, vlo);
                            let b32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, cur_lo, vlo);
                            let b64 = self.coerce_int(b32, FtlcTy::I32, FtlcTy::I64, false);
                            let hi = self.emit_binop(BinOp::Sub, FtlcTy::I64, self.emit_binop(BinOp::Sub, FtlcTy::I64, cur_hi, vhi), b64);
                            (lo, hi)
                        } else if trimmed.contains("and ") {
                            (self.emit_binop(BinOp::And, FtlcTy::I64, cur_lo, vlo), self.emit_binop(BinOp::And, FtlcTy::I64, cur_hi, vhi))
                        } else if trimmed.contains("or ") {
                            (self.emit_binop(BinOp::Or, FtlcTy::I64, cur_lo, vlo), self.emit_binop(BinOp::Or, FtlcTy::I64, cur_hi, vhi))
                        } else if trimmed.contains("xor ") {
                            (self.emit_binop(BinOp::Xor, FtlcTy::I64, cur_lo, vlo), self.emit_binop(BinOp::Xor, FtlcTy::I64, cur_hi, vhi))
                        } else if trimmed.contains("not ") {
                            let neg1 = self.emit_const(FtlcTy::I64, -1);
                            (self.emit_binop(BinOp::Xor, FtlcTy::I64, cur_lo, neg1), self.emit_binop(BinOp::Xor, FtlcTy::I64, cur_hi, neg1))
                        } else if trimmed.contains("neg ") {
                            let z = self.emit_const(FtlcTy::I64, 0);
                            let lo = self.emit_binop(BinOp::Sub, FtlcTy::I64, z, cur_lo);
                            let b32 = self.emit_binop(BinOp::Ne, FtlcTy::I32, cur_lo, z);
                            let b64 = self.coerce_int(b32, FtlcTy::I32, FtlcTy::I64, false);
                            let hi = self.emit_binop(BinOp::Sub, FtlcTy::I64, self.emit_binop(BinOp::Sub, FtlcTy::I64, z, cur_hi), b64);
                            (lo, hi)
                        } else if trimmed.contains("cmov") {
                            let is_signed = trimmed.contains("cmovl") || trimmed.contains("cmovg");
                            let is_max = trimmed.contains("cmovg") || trimmed.contains("cmova");
                            let eq_hi = self.emit_binop(BinOp::Eq, FtlcTy::I32, cur_hi, vhi);
                            let hi_cmp = match (is_max, is_signed) {
                                (true, true) => BinOp::Sgt,
                                (true, false) => BinOp::Ugt,
                                (false, true) => BinOp::Slt,
                                (false, false) => BinOp::Ult,
                            };
                            let lo_cmp = if is_max { BinOp::Ugt } else { BinOp::Ult };
                            let c_hi = self.emit_binop(hi_cmp, FtlcTy::I32, cur_hi, vhi);
                            let c_lo = self.emit_binop(lo_cmp, FtlcTy::I32, cur_lo, vlo);
                            let keep_cur = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, eq_hi, c_lo, c_hi) };
                            let rlo = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, keep_cur, cur_lo, vlo) };
                            let rhi = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, keep_cur, cur_hi, vhi) };
                            (rlo, rhi)
                        } else {
                            // atomic_swap_cmpxchg16b
                            (vlo, vhi)
                        };
                        self.emit_store(FtlcTy::I64, des_slot, dlo, 8);
                        self.emit_store(FtlcTy::I64, self.emit_ptr_add(des_slot, 8), dhi, 8);
                        let ok = unsafe {
                            (self.api.emit_atomic)(
                                self.ftlc_fn, self.cur_bb, ftlc_sys::AtomicOp::Cas16 as u8, 16,
                                FtlcTy::I64 as u8, dst, des_slot, exp_slot,
                            )
                        };
                        let ok32 = self.coerce_int(ok, FtlcTy::I64, FtlcTy::I32, false);
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, ok32, done_bb, loop_bb) };
                        self.cur_bb = done_bb;
                        let plo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, exp_slot, 8);
                        let phi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(exp_slot, 8), 8);
                        if let Some(pl) = out_ax {
                            let d = self.lower_place(pl);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(plo, FtlcTy::I64));
                        }
                        if let Some(pl) = out_dx {
                            let d = self.lower_place(pl);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(phi, FtlcTy::I64));
                        }
                    }
                } else {
                    let has_real_out = operands.iter().any(|op| {
                        matches!(
                            op,
                            mir::InlineAsmOperand::Out { place: Some(_), .. }
                                | mir::InlineAsmOperand::InOut { out_place: Some(_), .. }
                        )
                    });
                    if trimmed.contains("cmovnz") || trimmed.contains("cmovz") {
                        let is_nz = trimmed.contains("cmovnz");
                        if trimmed.starts_with("test ") && operands.len() == 3 {
                            if let (
                                mir::InlineAsmOperand::In { value: cond_op, .. },
                                mir::InlineAsmOperand::InOut { in_value: dst_in, out_place: Some(dst_out), .. },
                                mir::InlineAsmOperand::In { value: src_op, .. },
                            ) = (&operands[0], &operands[1], &operands[2]) {
                                let (cv, cl) = self.lower_operand(cond_op);
                                let (ci, ct) = self.val_as_scalar(cv, cl);
                                let c32 = self.coerce_int(ci, ct, FtlcTy::I32, false);
                                let cond = self.emit_binop(if is_nz { BinOp::Ne } else { BinOp::Eq }, FtlcTy::I32, c32, self.emit_const(FtlcTy::I32, 0));
                                let (dv, dl) = self.lower_operand(dst_in);
                                let (di, dt) = self.val_as_scalar(dv, dl);
                                let (sv, sl) = self.lower_operand(src_op);
                                let (si, st) = self.val_as_scalar(sv, sl);
                                let sc = self.coerce_int(si, st, dt, false);
                                let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, dt as u8, cond, sc, di) };
                                let d = self.lower_place(*dst_out);
                                self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(res, dt));
                            } else {
                                panic!("unsupported test+cmov InlineAsm operands: `{trimmed}`");
                            }
                        } else if trimmed.starts_with("xor ") && operands.len() == 4 {
                            if let (
                                mir::InlineAsmOperand::InOut { in_value: lhs_op, .. },
                                mir::InlineAsmOperand::In { value: rhs_op, .. },
                                mir::InlineAsmOperand::InOut { in_value: tmp_in, out_place: Some(tmp_out), .. },
                                mir::InlineAsmOperand::In { value: cond_op, .. },
                            ) = (&operands[0], &operands[1], &operands[2], &operands[3]) {
                                let (lv, ll) = self.lower_operand(lhs_op);
                                let (li, lt) = self.val_as_scalar(lv, ll);
                                let (rv, rl) = self.lower_operand(rhs_op);
                                let (ri, rt) = self.val_as_scalar(rv, rl);
                                let rc = self.coerce_int(ri, rt, lt, false);
                                let cond = self.emit_binop(if is_nz { BinOp::Ne } else { BinOp::Eq }, FtlcTy::I32, li, rc);
                                let (tv, tl) = self.lower_operand(tmp_in);
                                let (ti, tt) = self.val_as_scalar(tv, tl);
                                let (cv, cl) = self.lower_operand(cond_op);
                                let (ci, ct) = self.val_as_scalar(cv, cl);
                                let cc = self.coerce_int(ci, ct, tt, false);
                                let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, tt as u8, cond, cc, ti) };
                                let d = self.lower_place(*tmp_out);
                                self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(res, tt));
                            } else {
                                panic!("unsupported xor+cmov InlineAsm operands: `{trimmed}`");
                            }
                        } else {
                            panic!("unsupported InlineAsm with output operand in FTLC backend: `{trimmed}`");
                        }
                    } else if trimmed.starts_with("div ") || trimmed == "div" {
                        let mut div_val: Option<(*mut FtlcInst, FtlcTy)> = None;
                        let mut hi_val: Option<(*mut FtlcInst, FtlcTy)> = None;
                        let mut lo_val: Option<(*mut FtlcInst, FtlcTy)> = None;
                        let mut out_dx: Option<Place<'tcx>> = None;
                        let mut out_ax: Option<Place<'tcx>> = None;
                        for op in operands.iter() {
                            match op {
                                mir::InlineAsmOperand::In { value, .. } => {
                                    let (v, l) = self.lower_operand(value);
                                    div_val = Some(self.val_as_scalar(v, l));
                                }
                                mir::InlineAsmOperand::InOut { reg, in_value, out_place, .. } => {
                                    let r = format!("{reg:?}").to_ascii_lowercase();
                                    let (v, l) = self.lower_operand(in_value);
                                    let sv = self.val_as_scalar(v, l);
                                    if r.contains("dx") {
                                        hi_val = Some(sv);
                                        out_dx = *out_place;
                                    } else if r.contains("ax") {
                                        lo_val = Some(sv);
                                        out_ax = *out_place;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if let (Some((dv, dt)), Some((hv, ht)), Some((lv, lt))) = (div_val, hi_val, lo_val) {
                            let is_32 = trimmed.contains(":e") || ty_byte_size(dt) <= 4;
                            let (q, r, wt) = if is_32 {
                                let d64 = self.coerce_int(dv, dt, FtlcTy::I64, false);
                                let h64 = self.coerce_int(hv, ht, FtlcTy::I64, false);
                                let l64 = self.coerce_int(lv, lt, FtlcTy::I64, false);
                                let num = self.emit_binop(BinOp::Or, FtlcTy::I64, self.emit_binop(BinOp::Shl, FtlcTy::I64, h64, self.emit_const(FtlcTy::I64, 32)), l64);
                                let q64 = self.emit_binop(BinOp::UDiv, FtlcTy::I64, num, d64);
                                let r64 = self.emit_binop(BinOp::URem, FtlcTy::I64, num, d64);
                                (self.coerce_int(q64, FtlcTy::I64, FtlcTy::I32, false), self.coerce_int(r64, FtlcTy::I64, FtlcTy::I32, false), FtlcTy::I32)
                            } else {
                                let d64 = self.coerce_int(dv, dt, FtlcTy::I64, false);
                                let h64 = self.coerce_int(hv, ht, FtlcTy::I64, false);
                                let l64 = self.coerce_int(lv, lt, FtlcTy::I64, false);
                                let c0 = self.emit_const(FtlcTy::I64, 0);
                                let udiv = self.cx.get_or_declare_extern_c(
                                    "__udivti3",
                                    FtlcTy::I64,
                                    &[FtlcTy::I64, FtlcTy::I64, FtlcTy::I64, FtlcTy::I64],
                                );
                                let q64 = unsafe {
                                    (self.api.emit_call)(self.ftlc_fn, self.cur_bb, udiv, FtlcTy::I64 as u8, [l64, h64, d64, c0].as_ptr(), 4)
                                };
                                let prod = self.emit_binop(BinOp::Mul, FtlcTy::I64, q64, d64);
                                let r64 = self.emit_binop(BinOp::Sub, FtlcTy::I64, l64, prod);
                                (q64, r64, FtlcTy::I64)
                            };
                            if let Some(pl) = out_ax {
                                let d = self.lower_place(pl);
                                let ot = abi::layout_scalar_ty(d.layout).unwrap_or(wt);
                                self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(self.coerce_int(q, wt, ot, false), ot));
                            }
                            if let Some(pl) = out_dx {
                                let d = self.lower_place(pl);
                                let ot = abi::layout_scalar_ty(d.layout).unwrap_or(wt);
                                self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(self.coerce_int(r, wt, ot, false), ot));
                            }
                        } else {
                            panic!("unsupported div InlineAsm operands: `{trimmed}`");
                        }
                    } else if self.cx.is_aarch64
                        && !trimmed.contains('\n')
                        && !trimmed.contains(';')
                        && (trimmed.starts_with("fsqrt ") || trimmed == "fsqrt")
                    {
                        let mut in_val: Option<(*mut FtlcInst, FtlcTy)> = None;
                        let mut out_pl: Option<Place<'tcx>> = None;
                        for op in operands.iter() {
                            match op {
                                mir::InlineAsmOperand::Out { place: Some(dp), .. } => {
                                    out_pl = Some(*dp);
                                }
                                mir::InlineAsmOperand::In { value, .. } => {
                                    let (v, l) = self.lower_operand(value);
                                    in_val = Some(self.val_as_scalar(v, l));
                                }
                                mir::InlineAsmOperand::InOut { in_value, out_place: Some(dp), .. } => {
                                    let (v, l) = self.lower_operand(in_value);
                                    in_val = Some(self.val_as_scalar(v, l));
                                    out_pl = Some(*dp);
                                }
                                _ => {}
                            }
                        }
                        let (iv, it) = in_val.expect("fsqrt asm without input operand");
                        assert!(matches!(it, FtlcTy::F32 | FtlcTy::F64), "fsqrt asm requires F32/F64, got {it:?}");
                        let res = self.emit_unop(UnOp::FSqrt, it, iv);
                        if let Some(dp) = out_pl {
                            let d = self.lower_place(dp);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(res, it));
                        }
                    } else if self.cx.is_aarch64
                        && !trimmed.contains('\n')
                        && !trimmed.contains(';')
                        && (trimmed.starts_with("fmadd ") || trimmed == "fmadd")
                    {
                        // Resolve template placeholders `{d}, {n}, {m}, {a}` in order
                        let placeholders: Vec<usize> = template
                            .iter()
                            .filter_map(|p| match p {
                                rustc_ast::InlineAsmTemplatePiece::Placeholder { operand_idx, .. } => Some(*operand_idx),
                                _ => None,
                            })
                            .collect();
                        let mut op_vals: Vec<Option<(*mut FtlcInst, FtlcTy)>> = Vec::with_capacity(operands.len());
                        let mut out_pls: Vec<Option<Place<'tcx>>> = Vec::with_capacity(operands.len());
                        for op in operands.iter() {
                            match op {
                                mir::InlineAsmOperand::Out { place, .. } => {
                                    op_vals.push(None);
                                    out_pls.push(*place);
                                }
                                mir::InlineAsmOperand::In { value, .. } => {
                                    let (v, l) = self.lower_operand(value);
                                    op_vals.push(Some(self.val_as_scalar(v, l)));
                                    out_pls.push(None);
                                }
                                mir::InlineAsmOperand::InOut { in_value, out_place, .. } => {
                                    let (v, l) = self.lower_operand(in_value);
                                    op_vals.push(Some(self.val_as_scalar(v, l)));
                                    out_pls.push(*out_place);
                                }
                                _ => {
                                    op_vals.push(None);
                                    out_pls.push(None);
                                }
                            }
                        }
                        assert!(placeholders.len() >= 4, "fmadd asm expects 4 operands: `{trimmed}`");
                        let (xv, ft) = op_vals[placeholders[1]].expect("fmadd n operand missing");
                        let yv = op_vals[placeholders[2]].expect("fmadd m operand missing").0;
                        let zv = op_vals[placeholders[3]].expect("fmadd a operand missing").0;
                        assert!(matches!(ft, FtlcTy::F32 | FtlcTy::F64), "fmadd asm requires F32/F64, got {ft:?}");
                        let cname = if ft == FtlcTy::F64 { "fma" } else { "fmaf" };
                        let f = self.cx.get_or_declare_extern_c(cname, ft, &[ft, ft, ft]);
                        let res = unsafe {
                            (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, ft as u8, [xv, yv, zv].as_ptr(), 3)
                        };
                        if let Some(dp) = out_pls[placeholders[0]] {
                            let d = self.lower_place(dp);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(res, ft));
                        }
                    } else if self.cx.is_aarch64
                        && !trimmed.contains('\n')
                        && !trimmed.contains(';')
                        && (trimmed.starts_with("frintn ") || trimmed == "frintn")
                    {
                        let mut in_val: Option<(*mut FtlcInst, FtlcTy)> = None;
                        let mut out_pl: Option<Place<'tcx>> = None;
                        for op in operands.iter() {
                            match op {
                                mir::InlineAsmOperand::Out { place: Some(dp), .. } => {
                                    out_pl = Some(*dp);
                                }
                                mir::InlineAsmOperand::In { value, .. } => {
                                    let (v, l) = self.lower_operand(value);
                                    in_val = Some(self.val_as_scalar(v, l));
                                }
                                mir::InlineAsmOperand::InOut { in_value, out_place: Some(dp), .. } => {
                                    let (v, l) = self.lower_operand(in_value);
                                    in_val = Some(self.val_as_scalar(v, l));
                                    out_pl = Some(*dp);
                                }
                                _ => {}
                            }
                        }
                        let (iv, ft) = in_val.expect("frintn asm without input operand");
                        assert!(matches!(ft, FtlcTy::F32 | FtlcTy::F64), "frintn asm requires F32/F64, got {ft:?}");
                        let res = unsafe {
                            (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 0x08, iv)
                        };
                        if let Some(dp) = out_pl {
                            let d = self.lower_place(dp);
                            self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(res, ft));
                        }
                    } else if self.cx.is_aarch64
                        && !trimmed.contains('\n')
                        && !trimmed.contains(';')
                        && (trimmed.starts_with("cmeq ") || trimmed.starts_with("and "))
                        && trimmed.contains(".16b")
                    {
                        let mut ins: Vec<*mut FtlcInst> = Vec::new();
                        let mut out_pl: Option<Place<'tcx>> = None;
                        for op in operands.iter() {
                            match op {
                                mir::InlineAsmOperand::Out { place: Some(dp), .. } => {
                                    out_pl = Some(*dp);
                                }
                                mir::InlineAsmOperand::In { value, .. } => {
                                    let (v, l) = self.lower_operand(value);
                                    let (vv, _) = self.val_as_vec(v, l);
                                    ins.push(vv);
                                }
                                mir::InlineAsmOperand::InOut { in_value, out_place: Some(dp), .. } => {
                                    let (v, l) = self.lower_operand(in_value);
                                    let (vv, _) = self.val_as_vec(v, l);
                                    ins.push(vv);
                                    out_pl = Some(*dp);
                                }
                                _ => {}
                            }
                        }
                        if trimmed.starts_with("cmeq ") && ins.len() == 1 && trimmed.contains("#0") {
                            let z = self.emit_const(FtlcTy::I8, 0);
                            let zv = unsafe {
                                (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I8 as u8, 0, z)
                            };
                            ins.push(zv);
                        }
                        assert!(ins.len() >= 2, "cmeq/and .16b asm requires 2 inputs: `{trimmed}`");
                        let bop = if trimmed.starts_with("cmeq ") { BinOp::Eq } else { BinOp::And };
                        let res = unsafe {
                            (self.api.emit_vbinop)(
                                self.ftlc_fn,
                                self.cur_bb,
                                bop as u8,
                                FtlcTy::V128 as u8,
                                FtlcTy::I8 as u8,
                                ins[0],
                                ins[1],
                            )
                        };
                        if let Some(dp) = out_pl {
                            let d = self.lower_place(dp);
                            self.emit_store(FtlcTy::V128, d.ptr, res, d.layout.align.bytes().max(1) as u32);
                        }
                    } else if self.cx.is_aarch64
                        && !trimmed.contains('\n')
                        && !trimmed.contains(';')
                        && trimmed.starts_with("shrn ")
                        && trimmed.contains(".8b")
                        && trimmed.contains(".8h")
                    {
                        let mut in_ptr: Option<*mut FtlcInst> = None;
                        let mut out_pl: Option<Place<'tcx>> = None;
                        let mut const_shift: Option<i64> = None;
                        for op in operands.iter() {
                            match op {
                                mir::InlineAsmOperand::Out { place: Some(dp), .. } => {
                                    out_pl = Some(*dp);
                                }
                                mir::InlineAsmOperand::In { value, .. } => {
                                    let (v, l) = self.lower_operand(value);
                                    in_ptr = Some(self.val_as_ptr(v, l));
                                }
                                mir::InlineAsmOperand::InOut { in_value, out_place: Some(dp), .. } => {
                                    let (v, l) = self.lower_operand(in_value);
                                    in_ptr = Some(self.val_as_ptr(v, l));
                                    out_pl = Some(*dp);
                                }
                                mir::InlineAsmOperand::Const { value } => {
                                    let c = self.monomorphize(value.const_);
                                    if let Some(bits) = c.try_eval_bits(self.cx.tcx, self.cx.typing_env()) {
                                        const_shift = Some(bits as i64);
                                    }
                                }
                                _ => {}
                            }
                        }
                        let shift = const_shift
                            .or_else(|| {
                                trimmed.split('#').nth(1).and_then(|s| {
                                    let t = s.trim_start();
                                    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                                        let digits: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
                                        i64::from_str_radix(&digits, 16).ok()
                                    } else {
                                        let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
                                        digits.parse::<i64>().ok()
                                    }
                                })
                            })
                            .unwrap_or(4);
                        if let (Some(ap), Some(dp)) = (in_ptr, out_pl) {
                            let d = self.lower_place(dp);
                            let sh = self.emit_const(FtlcTy::I32, shift);
                            let mut out = Vec::with_capacity(8);
                            for i in 0..8i64 {
                                let x = self.emit_load(FtlcTy::I16, FtlcTy::I16, false, self.emit_ptr_add(ap, i * 2), 2);
                                let x32 = self.coerce_int(x, FtlcTy::I16, FtlcTy::I32, false);
                                let r32 = self.emit_binop(BinOp::Shr, FtlcTy::I32, x32, sh);
                                out.push(self.coerce_int(r32, FtlcTy::I32, FtlcTy::I8, false));
                            }
                            for (i, v) in out.into_iter().enumerate() {
                                self.emit_store(FtlcTy::I8, self.emit_ptr_add(d.ptr, i as i64), v, 1);
                            }
                            if d.layout.size.bytes() == 16 {
                                let z64 = self.emit_const(FtlcTy::I64, 0);
                                self.emit_store(FtlcTy::I64, self.emit_ptr_add(d.ptr, 8), z64, d.layout.align.bytes().min(8).max(1) as u32);
                            }
                        }
                    } else if self.cx.is_aarch64
                        && !trimmed.contains('\n')
                        && !trimmed.contains(';')
                        && trimmed.starts_with("mrs ")
                        && trimmed.contains("dit")
                    {
                        for op in operands.iter() {
                            if let mir::InlineAsmOperand::Out { place: Some(dp), .. } = op {
                                let d = self.lower_place(*dp);
                                let dt = abi::layout_scalar_ty(d.layout).unwrap_or(FtlcTy::I64);
                                self.store_val_to_ptr(d.ptr, d.layout, Val::Scalar(self.emit_const(dt, 0), dt));
                            }
                        }
                    } else if has_real_out {
                        panic!("unsupported InlineAsm with output operand in FTLC backend: `{trimmed}`");
                    } else {
                        unsafe {
                            (self.api.emit_atomic)(
                                self.ftlc_fn,
                                self.cur_bb,
                                ftlc_sys::AtomicOp::Fence as u8,
                                0,
                                FtlcTy::None as u8,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                            );
                        }
                    }
                }
                if let Some(&t) = targets.first() {
                    let tbb = self.bb_map[t.as_usize()];
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                } else {
                    unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
                }
            }
            TerminatorKind::Unreachable => unsafe {
                if self.cur_bb != self.bb_map[0] {
                    (self.api.block_set_cold)(self.cur_bb, 1);
                }
                (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb);
            },
            TerminatorKind::UnwindResume => {
                if self.cx.unwind_enabled {
                    unsafe {
                        if self.cur_bb != self.bb_map[0] {
                            (self.api.block_set_cold)(self.cur_bb, 1);
                        }
                    }
                    let slot = self.get_or_create_exc_ptr_slot();
                    let exc = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, slot, 8);
                    let resume_fn = self.cx.get_unwind_resume_fn();
                    unsafe {
                        (self.api.emit_call)(
                            self.ftlc_fn,
                            self.cur_bb,
                            resume_fn,
                            FtlcTy::None as u8,
                            [exc].as_ptr(),
                            1,
                        );
                        (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb);
                    }
                } else {
                    unsafe {
                        if self.cur_bb != self.bb_map[0] {
                            (self.api.block_set_cold)(self.cur_bb, 1);
                        }
                        (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb);
                    }
                }
            }
            TerminatorKind::UnwindTerminate(reason) => {
                unsafe {
                    if self.cur_bb != self.bb_map[0] {
                        (self.api.block_set_cold)(self.cur_bb, 1);
                    }
                }
                if self.cx.unwind_enabled {
                    let def_id = self.cx.tcx.require_lang_item(reason.lang_item(), DUMMY_SP);
                    let inst = Instance::mono(self.cx.tcx, def_id);
                    let callee = self.cx.get_or_declare_fn(inst);
                    let mut cargs = Vec::new();
                    if inst.def.requires_caller_location(self.cx.tcx) {
                        let loc_layout = self.cx.layout_of(self.cx.tcx.types.usize);
                        let loc_val = self.current_caller_location_val(self.mir.span, loc_layout);
                        let (lv, _) = self.val_as_scalar(loc_val, loc_layout);
                        cargs.push(lv);
                    }
                    unsafe {
                        (self.api.emit_call)(
                            self.ftlc_fn,
                            self.cur_bb,
                            callee,
                            FtlcTy::None as u8,
                            cargs.as_ptr(),
                            cargs.len(),
                        );
                    }
                }
                unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
            }
            other => panic!("unsupported TerminatorKind in FTLC backend: {other:?}"),
        }
    }

    fn current_caller_location_val(&mut self, span: Span, loc_layout: TyAndLayout<'tcx>) -> Val {
        if let Some(loc) = self.caller_location {
            Val::Scalar(loc, FtlcTy::I64)
        } else {
            let cv = self.cx.tcx.span_as_caller_location(span);
            self.lower_const_value(cv, loc_layout)
        }
    }

    fn get_or_create_exc_ptr_slot(&mut self) -> *mut FtlcInst {
        if let Some(slot) = self.exc_ptr_slot {
            return slot;
        }
        let slot = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, 8, 8) };
        self.exc_ptr_slot = Some(slot);
        slot
    }

    fn get_or_create_cleanup_lp(&mut self, cleanup_bb: BasicBlock) -> *mut FtlcBlock {
        if let Some(&lp) = self.cleanup_lp_cache.get(&cleanup_bb) {
            return lp;
        }
        let slot = self.get_or_create_exc_ptr_slot();
        let lp = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
        unsafe { (self.api.block_set_handler)(lp) };
        let exc = unsafe { (self.api.emit_eh_exc_ptr)(self.ftlc_fn, lp) };
        unsafe { (self.api.emit_store)(self.ftlc_fn, lp, FtlcTy::I64 as u8, slot, exc, 8) };
        let target = self.bb_map[cleanup_bb.as_usize()];
        unsafe { (self.api.emit_br)(self.ftlc_fn, lp, target) };
        self.cleanup_lp_cache.insert(cleanup_bb, lp);
        lp
    }

    fn get_or_create_terminate_lp(&mut self, reason: UnwindTerminateReason) -> *mut FtlcBlock {
        let key = match reason {
            UnwindTerminateReason::Abi => 0u8,
            UnwindTerminateReason::InCleanup => 1u8,
        };
        if let Some(&lp) = self.terminate_lp_cache.get(&key) {
            return lp;
        }
        let lp = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
        unsafe { (self.api.block_set_handler)(lp) };
        let def_id = self.cx.tcx.require_lang_item(reason.lang_item(), DUMMY_SP);
        let inst = Instance::mono(self.cx.tcx, def_id);
        let callee = self.cx.get_or_declare_fn(inst);
        let mut cargs = Vec::new();
        if inst.def.requires_caller_location(self.cx.tcx) {
            let saved = self.cur_bb;
            self.cur_bb = lp;
            let loc_layout = self.cx.layout_of(self.cx.tcx.types.usize);
            let loc_val = self.current_caller_location_val(self.mir.span, loc_layout);
            let (lv, _) = self.val_as_scalar(loc_val, loc_layout);
            cargs.push(lv);
            self.cur_bb = saved;
        }
        unsafe {
            (self.api.emit_call)(
                self.ftlc_fn,
                lp,
                callee,
                FtlcTy::None as u8,
                cargs.as_ptr(),
                cargs.len(),
            );
            (self.api.emit_unreachable)(self.ftlc_fn, lp);
        }
        self.terminate_lp_cache.insert(key, lp);
        lp
    }

    fn normalize_unwind(&self, unwind: UnwindAction) -> UnwindAction {
        match unwind {
            UnwindAction::Cleanup(cbb)
                if !self.cx.unwind_enabled || self.cx.is_trivial_cleanup_bb(self.instance, self.mir, cbb) =>
            {
                UnwindAction::Continue
            }
            other => other,
        }
    }

    fn emit_invoke_edge(&mut self, call_inst: *mut FtlcInst, normal_bb: *mut FtlcBlock, unwind: UnwindAction) {
        let unwind = self.normalize_unwind(unwind);
        if !self.cx.unwind_enabled {
            unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, normal_bb) };
            return;
        }
        match unwind {
            UnwindAction::Cleanup(cbb) => {
                let lp = self.get_or_create_cleanup_lp(cbb);
                unsafe {
                    (self.api.func_add_eh_edge)(self.ftlc_fn, call_inst, lp, 0);
                    let chk = (self.api.emit_eh_edge_check)(self.ftlc_fn, self.cur_bb);
                    (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, chk, lp, normal_bb);
                }
            }
            UnwindAction::Terminate(reason) => {
                let lp = self.get_or_create_terminate_lp(reason);
                unsafe {
                    (self.api.func_add_eh_edge)(self.ftlc_fn, call_inst, lp, 2);
                    let chk = (self.api.emit_eh_edge_check)(self.ftlc_fn, self.cur_bb);
                    (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, chk, lp, normal_bb);
                }
            }
            UnwindAction::Continue | UnwindAction::Unreachable => unsafe {
                (self.api.emit_br)(self.ftlc_fn, self.cur_bb, normal_bb);
            },
        }
    }

    fn lower_assert_panic_call(&mut self, msg: &mir::AssertMessage<'tcx>, unwind: UnwindAction, span: Span) {
        let unwind = self.normalize_unwind(unwind);
        let loc_layout = self.cx.layout_of(self.cx.tcx.types.usize);
        let loc_val = self.current_caller_location_val(span, loc_layout);
        let (loc_ptr, _) = self.val_as_scalar(loc_val, loc_layout);

        let call_inst = match msg {
            AssertKind::BoundsCheck { len, index } => {
                let (idx_v, idx_l) = self.lower_operand(index);
                let (idx_i, idx_t) = self.val_as_scalar(idx_v, idx_l);
                let idx64 = self.coerce_int(idx_i, idx_t, FtlcTy::I64, false);
                let (len_v, len_l) = self.lower_operand(len);
                let (len_i, len_t) = self.val_as_scalar(len_v, len_l);
                let len64 = self.coerce_int(len_i, len_t, FtlcTy::I64, false);
                let def_id = self.cx.tcx.require_lang_item(LangItem::PanicBoundsCheck, DUMMY_SP);
                let callee = self.cx.get_or_declare_fn(Instance::mono(self.cx.tcx, def_id));
                unsafe {
                    (self.api.emit_call)(
                        self.ftlc_fn,
                        self.cur_bb,
                        callee,
                        FtlcTy::None as u8,
                        [idx64, len64, loc_ptr].as_ptr(),
                        3,
                    )
                }
            }
            AssertKind::MisalignedPointerDereference { required, found } => {
                let (req_v, req_l) = self.lower_operand(required);
                let (req_i, req_t) = self.val_as_scalar(req_v, req_l);
                let req64 = self.coerce_int(req_i, req_t, FtlcTy::I64, false);
                let (fnd_v, fnd_l) = self.lower_operand(found);
                let (fnd_i, fnd_t) = self.val_as_scalar(fnd_v, fnd_l);
                let fnd64 = self.coerce_int(fnd_i, fnd_t, FtlcTy::I64, false);
                let def_id = self.cx.tcx.require_lang_item(LangItem::PanicMisalignedPointerDereference, DUMMY_SP);
                let callee = self.cx.get_or_declare_fn(Instance::mono(self.cx.tcx, def_id));
                unsafe {
                    (self.api.emit_call)(
                        self.ftlc_fn,
                        self.cur_bb,
                        callee,
                        FtlcTy::None as u8,
                        [req64, fnd64, loc_ptr].as_ptr(),
                        3,
                    )
                }
            }
            AssertKind::NullPointerDereference => {
                let def_id = self.cx.tcx.require_lang_item(LangItem::PanicNullPointerDereference, DUMMY_SP);
                let callee = self.cx.get_or_declare_fn(Instance::mono(self.cx.tcx, def_id));
                unsafe {
                    (self.api.emit_call)(
                        self.ftlc_fn,
                        self.cur_bb,
                        callee,
                        FtlcTy::None as u8,
                        [loc_ptr].as_ptr(),
                        1,
                    )
                }
            }
            AssertKind::InvalidEnumConstruction(source) => {
                let (sv, sl) = self.lower_operand(source);
                let (lo, hi) = self.val_as_i128(sv, sl);
                let def_id = self.cx.tcx.require_lang_item(LangItem::PanicInvalidEnumConstruction, DUMMY_SP);
                let callee = self.cx.get_or_declare_fn(Instance::mono(self.cx.tcx, def_id));
                unsafe {
                    (self.api.emit_call)(
                        self.ftlc_fn,
                        self.cur_bb,
                        callee,
                        FtlcTy::None as u8,
                        [lo, hi, loc_ptr].as_ptr(),
                        3,
                    )
                }
            }
            other => {
                let text = match other {
                    AssertKind::Overflow(MirBinOp::Add, ..) => "attempt to add with overflow",
                    AssertKind::Overflow(MirBinOp::Sub, ..) => "attempt to subtract with overflow",
                    AssertKind::Overflow(MirBinOp::Mul, ..) => "attempt to multiply with overflow",
                    AssertKind::Overflow(MirBinOp::Div, ..) => "attempt to divide with overflow",
                    AssertKind::Overflow(MirBinOp::Rem, ..) => "attempt to calculate the remainder with overflow",
                    AssertKind::Overflow(MirBinOp::Shl, ..) => "attempt to shift left with overflow",
                    AssertKind::Overflow(MirBinOp::Shr, ..) => "attempt to shift right with overflow",
                    AssertKind::OverflowNeg(_) => "attempt to negate with overflow",
                    AssertKind::DivisionByZero(_) => "attempt to divide by zero",
                    AssertKind::RemainderByZero(_) => "attempt to calculate the remainder with a divisor of zero",
                    AssertKind::ResumedAfterReturn(_) => "async fn resumed after completion",
                    AssertKind::ResumedAfterPanic(_) => "async fn resumed after panicking",
                    AssertKind::ResumedAfterDrop(_) => "async fn resumed after async drop",
                    _ => "assertion failed",
                };
                let bytes = text.as_bytes();
                let sidx = self.cx.ftlc.add_string(bytes);
                let ptr = unsafe { (self.api.emit_str_addr)(self.ftlc_fn, self.cur_bb, sidx) };
                let len = self.emit_const(FtlcTy::I64, bytes.len() as i64);
                let def_id = self.cx.tcx.require_lang_item(LangItem::Panic, DUMMY_SP);
                let callee = self.cx.get_or_declare_fn(Instance::mono(self.cx.tcx, def_id));
                unsafe {
                    (self.api.emit_call)(
                        self.ftlc_fn,
                        self.cur_bb,
                        callee,
                        FtlcTy::None as u8,
                        [ptr, len, loc_ptr].as_ptr(),
                        3,
                    )
                }
            }
        };

        if self.cx.unwind_enabled && matches!(unwind, UnwindAction::Cleanup(_) | UnwindAction::Terminate(_)) {
            let unreach_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
            unsafe { (self.api.emit_unreachable)(self.ftlc_fn, unreach_bb) };
            self.emit_invoke_edge(call_inst, unreach_bb, unwind);
        } else {
            unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
        }
    }

    fn lower_call(
        &mut self,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        destination: Place<'tcx>,
        target: Option<BasicBlock>,
        unwind: UnwindAction,
        fn_span: rustc_span::Span,
    ) {
        let func_ty = self.monomorphize(func.ty(self.mir, self.cx.tcx));
        let dst_ref = self.lower_place(destination);

        let mut direct_fn: Option<*mut FtlcFn> = None;
        let mut indirect_ptr: Option<*mut FtlcInst> = None;
        let call_abi: LoweredFnAbi;
        let mut prepend_self_ptr: Option<*mut FtlcInst> = None;
        let mut needs_caller_loc = false;

        let fn_sig = func_ty.fn_sig(self.cx.tcx);
        let fixed_len = fn_sig.inputs().skip_binder().len();
        let extra_args: &'tcx ty::List<Ty<'tcx>> = if fn_sig.c_variadic() && args.len() > fixed_len {
            let extra: Vec<Ty<'tcx>> = args[fixed_len..]
                .iter()
                .map(|a| self.monomorphize(a.node.ty(self.mir, self.cx.tcx)))
                .collect();
            self.cx.tcx.mk_type_list(&extra)
        } else {
            ty::List::empty()
        };

        if let ty::FnDef(def_id, substs) = func_ty.kind() {
            let substs = substs.skip_binder();
            let inst = Instance::expect_resolve(
                self.cx.tcx,
                self.cx.typing_env(),
                def_id,
                substs,
                rustc_span::DUMMY_SP,
            );

            // No-op drop glue (`drop_in_place` on Copy/non-Drop types) is not emitted as a MonoItem
            if matches!(inst.def, InstanceKind::Shim(ty::ShimKind::DropGlue(_, None))) {
                if let Some(t) = target {
                    let tbb = self.bb_map[t.as_usize()];
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                } else {
                    unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
                }
                return;
            }

            if let InstanceKind::Intrinsic(intr_def_id) = inst.def {
                let name = self.cx.tcx.item_name(intr_def_id);
                if self.try_lower_intrinsic(name.as_str(), substs, args, dst_ref, destination) {
                    if let Some(t) = target {
                        let tbb = self.bb_map[t.as_usize()];
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                    } else {
                        unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
                    }
                    return;
                }
            }

            if fn_sig.abi() == rustc_abi::ExternAbi::LlvmIntrinsic {
                let sym = self
                    .cx
                    .tcx
                    .codegen_fn_attrs(inst.def_id())
                    .symbol_name
                    .unwrap_or_else(|| self.cx.tcx.item_name(inst.def_id()));
                if self.try_lower_llvm_intrinsic(sym.as_str(), args, dst_ref) {
                    if let Some(t) = target {
                        let tbb = self.bb_map[t.as_usize()];
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                    } else {
                        unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
                    }
                    return;
                }
                panic!("unsupported LLVM intrinsic: {}", sym.as_str());
            }

            if matches!(fn_sig.abi(), rustc_abi::ExternAbi::C { .. }) {
                if self.cx.has_avx2 && args.len() == 1 {
                    let sym_name = self.cx.tcx.symbol_name(inst).name;
                    let round_intr = match sym_name {
                        "floorf" => Some("floorf32"),
                        "floor" => Some("floorf64"),
                        "ceilf" => Some("ceilf32"),
                        "ceil" => Some("ceilf64"),
                        "truncf" => Some("truncf32"),
                        "trunc" => Some("truncf64"),
                        "rintf" => Some("round_ties_even_f32"),
                        "rint" => Some("round_ties_even_f64"),
                        "roundf" => Some("roundf32"),
                        "round" => Some("roundf64"),
                        _ => None,
                    };
                    if let Some(iname) = round_intr {
                        let a_ty = self.monomorphize(args[0].node.ty(self.mir, self.cx.tcx));
                        let ok = (iname.ends_with("f32") && a_ty == self.cx.tcx.types.f32)
                            || (iname.ends_with("f64") && a_ty == self.cx.tcx.types.f64);
                        if ok && self.try_lower_intrinsic(iname, inst.args, args, dst_ref, destination) {
                            if let Some(t) = target {
                                let tbb = self.bb_map[t.as_usize()];
                                unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                            } else {
                                unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
                            }
                            return;
                        }
                    }
                }
            }

            // Direct inline lowering of ultra-hot core primitives (`read_unaligned`,
            // `write_unaligned`, `core_arch::simd::Simd::splat`) to avoid out-of-line
            // sret calls, caller-save YMM spills, and vzeroupper inside AVX2 loops.
            if let Some(t) = target {
                if self.cx.tcx.crate_name(inst.def_id().krate) == rustc_span::sym::core {
                    if let Some(item_name) = self.cx.tcx.opt_item_name(inst.def_id()) {
                        let name_str = item_name.as_str();
                        if matches!(name_str, "read_unaligned" | "write_unaligned" | "splat") {
                    let def_path = self.cx.tcx.def_path_debug_str(inst.def_id());
                    if name_str == "read_unaligned"
                        && args.len() == 1
                        && def_path.contains("::ptr::")
                        && dst_ref.layout.is_sized()
                        && dst_ref.layout.size.bytes() <= 64
                    {
                        let (src_v, src_l) = self.lower_operand(&args[0].node);
                        let (src_p, _) = self.val_as_scalar(src_v, src_l);
                        let sz = dst_ref.layout.size.bytes();
                        if sz > 0 {
                            if matches!(dst_ref.layout.backend_repr, BackendRepr::SimdVector { .. }) {
                                if let Some(vty) = self.native_vec_ty(sz) {
                                    let v = self.emit_load(vty, vty, false, src_p, 1);
                                    self.emit_store(vty, dst_ref.ptr, v, dst_ref.layout.align.bytes().max(1) as u32);
                                } else {
                                    self.emit_memcopy(dst_ref.ptr, src_p, sz as i64, 1);
                                }
                            } else {
                                self.emit_memcopy(dst_ref.ptr, src_p, sz as i64, 1);
                            }
                        }
                        let tbb = self.bb_map[t.as_usize()];
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                        return;
                    }
                    if name_str == "write_unaligned"
                        && args.len() == 2
                        && def_path.contains("::ptr::")
                    {
                        let val_ty = self.monomorphize(args[1].node.ty(self.mir, self.cx.tcx));
                        let val_layout = self.cx.layout_of(val_ty);
                        if val_layout.is_sized() && val_layout.size.bytes() <= 64 {
                            let (dst_v, dst_l) = self.lower_operand(&args[0].node);
                            let (dst_p, _) = self.val_as_scalar(dst_v, dst_l);
                            let (val_v, val_l) = self.lower_operand(&args[1].node);
                            let sz = val_l.size.bytes();
                            if sz > 0 {
                                if matches!(val_l.backend_repr, BackendRepr::SimdVector { .. }) {
                                    if let Some(vty) = self.native_vec_ty(sz) {
                                        let (v, _) = self.val_as_vec(val_v, val_l);
                                        self.emit_store(vty, dst_p, v, 1);
                                    } else {
                                        let src_p = self.val_as_ptr(val_v, val_l);
                                        self.emit_memcopy(dst_p, src_p, sz as i64, 1);
                                    }
                                } else {
                                    let src_p = self.val_as_ptr(val_v, val_l);
                                    self.emit_memcopy(dst_p, src_p, sz as i64, 1);
                                }
                            }
                            let tbb = self.bb_map[t.as_usize()];
                            unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                            return;
                        }
                    }
                    if name_str == "splat"
                        && args.len() == 1
                        && def_path.contains("::core_arch::simd::")
                        && matches!(dst_ref.layout.backend_repr, BackendRepr::SimdVector { .. })
                    {
                        let arg_ty = self.monomorphize(args[0].node.ty(self.mir, self.cx.tcx));
                        if !arg_ty.is_bool()
                            && self.lower_simd_intrinsic("simd_splat", inst.args, args, dst_ref, destination)
                        {
                            let tbb = self.bb_map[t.as_usize()];
                            unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
                            return;
                        }
                    }
                    }
                    }
                }
            }

            needs_caller_loc = inst.def.requires_caller_location(self.cx.tcx);
            if let InstanceKind::Virtual(_, vtable_idx) = inst.def {
                let (data_ptr, vtable_ptr) = match &args[0].node {
                    Operand::Copy(p) | Operand::Move(p) => {
                        let pr = self.lower_place(*p);
                        if let Some(meta) = pr.extra {
                            (pr.ptr, meta)
                        } else {
                            let (self_v, self_l) = self.lower_operand(&args[0].node);
                            match self_v {
                                Val::Pair(d, _, vt, _) => (d, vt),
                                _ => panic!("virtual call receiver is not a fat pointer: {self_l:?}"),
                            }
                        }
                    }
                    _ => {
                        let (self_v, self_l) = self.lower_operand(&args[0].node);
                        match self_v {
                            Val::Pair(d, _, vt, _) => (d, vt),
                            _ => panic!("virtual call receiver is not a fat pointer: {self_l:?}"),
                        }
                    }
                };
                let slot_off = (vtable_idx as i64) * 8;
                let fn_slot = self.emit_ptr_add(vtable_ptr, slot_off);
                let fn_ptr = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, fn_slot, 8);
                indirect_ptr = Some(fn_ptr);
                prepend_self_ptr = Some(data_ptr);
                call_abi = self.cx.fn_abi_of_instance_with_extra(inst, extra_args);
            } else {
                direct_fn = Some(self.cx.get_or_declare_fn(inst));
                call_abi = self.cx.fn_abi_of_instance_with_extra(inst, extra_args);
            }
        } else if let ty::FnPtr(sig_tys, hdr) = func_ty.kind() {
            let devirt = match func {
                Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => {
                    self.bb_fn_ptr.get(&p.local).copied()
                }
                _ => None,
            };
            if let Some(callee) = devirt {
                direct_fn = Some(callee);
            } else {
                let (fv, fl) = self.lower_operand(func);
                let (fp, _) = self.val_as_scalar(fv, fl);
                indirect_ptr = Some(fp);
            }
            call_abi = self.cx.fn_abi_of_fn_ptr_with_extra(sig_tys.with(hdr), extra_args);
        } else {
            panic!("unsupported call callee type {func_ty:?}");
        }

        let abi = call_abi;
        let mut call_args: Vec<*mut FtlcInst> = Vec::new();
        if abi.has_sret {
            call_args.push(dst_ref.ptr);
        }

        // Build lowered (Val, Layout) list, unpacking final tuple arg for ExternAbi::RustCall
        let is_rust_call = fn_sig.abi() == rustc_abi::ExternAbi::RustCall;
        let mut flat_args: Vec<(Val, TyAndLayout<'tcx>)> = Vec::with_capacity(abi.args.len());
        for (i, sp_arg) in args.iter().enumerate() {
            if i == 0 && prepend_self_ptr.is_some() {
                let self_p = prepend_self_ptr.unwrap();
                let l = self.cx.layout_of(self.cx.tcx.types.usize);
                flat_args.push((Val::Scalar(self_p, FtlcTy::I64), l));
                continue;
            }
            let (av, al) = self.lower_operand(&sp_arg.node);
            if is_rust_call && i + 1 == args.len() && matches!(al.ty.kind(), ty::Tuple(_)) {
                let nf = al.fields.count();
                if nf > 0 {
                    let tp = self.val_as_ptr(av, al);
                    for fi in 0..nf {
                        let fl = al.field(self.cx, fi);
                        let foff = al.fields.offset(fi).bytes() as i64;
                        let fp = self.emit_ptr_add(tp, foff);
                        let fv = self.load_val_from_ptr(fp, fl);
                        flat_args.push((fv, fl));
                    }
                }
            } else {
                flat_args.push((av, al));
            }
        }
        if needs_caller_loc {
            let loc_layout = self.cx.layout_of(self.cx.tcx.types.usize);
            let loc_val = if let Some(loc) = self.caller_location {
                Val::Scalar(loc, FtlcTy::I64)
            } else {
                let cv = self.cx.tcx.span_as_caller_location(fn_span);
                self.lower_const_value(cv, loc_layout)
            };
            flat_args.push((loc_val, loc_layout));
        }

        let mut indirect_stack_mask: u64 = 0;
        for ((av, al), kind) in flat_args.into_iter().zip(abi.args.iter()) {
            match kind {
                ArgAbiKind::Ignore => {}
                ArgAbiKind::Direct(t) => {
                    let v = match av {
                        Val::Pair(..) => {
                            let p = self.val_as_ptr(av, al);
                            self.emit_load(*t, *t, false, p, al.align.bytes().max(1) as u32)
                        }
                        Val::ByRef(p) if abi::is_hfa_or_hva_ty(*t) => {
                            self.emit_load(*t, *t, false, p, al.align.bytes().max(1) as u32)
                        }
                        _ => {
                            let (vi, vt) = self.val_as_scalar(av, al);
                            let mut vc = self.coerce_abi_scalar(vi, vt, *t);
                            if let Some(pa) = abi.param_attrs.get(call_args.len()) {
                                if pa.sext_narrow && matches!(*t, FtlcTy::I8 | FtlcTy::I16) {
                                    vc = self.emit_unop(UnOp::SExt, *t, vc);
                                }
                            }
                            vc
                        }
                    };
                    call_args.push(v);
                }
                ArgAbiKind::Pair(ta, tb) => match av {
                    Val::Pair(a, vta, b, vtb) => {
                        call_args.push(self.coerce_abi_scalar(a, vta, *ta));
                        call_args.push(self.coerce_abi_scalar(b, vtb, *tb));
                    }
                    Val::ByRef(p) => {
                        let (a, b) = self.load_abi_pair_from_ptr(p, al, *ta, *tb);
                        call_args.push(a);
                        call_args.push(b);
                    }
                    _ => panic!("expected Pair arg for {:?}", al.ty),
                },
                ArgAbiKind::Multi(ts, count) => {
                    let src = self.val_as_ptr(av, al);
                    let base_align = al.align.bytes().max(1) as u32;
                    let mut off = 0i64;
                    for k in 0..(*count as usize) {
                        let t = ts[k];
                        let sz = ty_byte_size(t);
                        let ep = self.emit_ptr_add(src, off);
                        call_args.push(self.emit_load(t, t, false, ep, base_align.min(sz)));
                        off += sz as i64;
                    }
                }
                ArgAbiKind::WidePair { a_is_128, ta, b_is_128, tb, b_offset } => {
                    let src = self.val_as_ptr(av, al);
                    let align = al.align.bytes().max(1) as u32;
                    if *a_is_128 {
                        let lo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, src, align.min(8));
                        let hi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(src, 8), align.min(8));
                        call_args.push(lo);
                        call_args.push(hi);
                    } else {
                        let a = self.emit_load(*ta, *ta, false, src, ty_byte_size(*ta).min(align));
                        call_args.push(a);
                    }
                    let pb = self.emit_ptr_add(src, *b_offset as i64);
                    if *b_is_128 {
                        let lo = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, pb, align.min(8));
                        let hi = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(pb, 8), align.min(8));
                        call_args.push(lo);
                        call_args.push(hi);
                    } else {
                        let b = self.emit_load(*tb, *tb, false, pb, ty_byte_size(*tb).min(align));
                        call_args.push(b);
                    }
                }
                ArgAbiKind::Indirect { .. } => {
                    let p = self.val_as_ptr(av, al);
                    call_args.push(p);
                }
                ArgAbiKind::ByVal { size, align, qwords } => {
                    let src = self.val_as_ptr(av, al);
                    for q in 0..*qwords {
                        let off = (q as u64) * 8;
                        let chunk = (*size - off).min(8);
                        let ptr_q = self.emit_ptr_add(src, off as i64);
                        let (v, vt) = self.load_int_bytes(ptr_q, chunk, (*align).min(chunk as u32));
                        let v64 = self.coerce_int(v, vt, FtlcTy::I64, false);
                        if call_args.len() < 64 {
                            indirect_stack_mask |= 1u64 << call_args.len();
                        }
                        call_args.push(v64);
                    }
                }
            }
        }

        let mut indirect_even_mask: u64 = 0;
        for (idx, pa) in abi.param_attrs.iter().enumerate() {
            if idx < 64 {
                if pa.on_stack {
                    indirect_stack_mask |= 1u64 << idx;
                }
                if pa.align_even {
                    indirect_even_mask |= 1u64 << idx;
                }
            }
        }
        let call_ret_ty = match abi.ret_ftlc_ty {
            FtlcTy::I8 | FtlcTy::I16 => FtlcTy::I32,
            other => other,
        };
        let call_inst = if let Some(callee) = direct_fn {
            unsafe {
                (self.api.emit_call)(
                    self.ftlc_fn,
                    self.cur_bb,
                    callee,
                    call_ret_ty as u8,
                    call_args.as_ptr(),
                    call_args.len(),
                )
            }
        } else if self.cx.is_aarch64 {
            let fp = indirect_ptr.unwrap();
            unsafe {
                (self.api.emit_call_indirect_a64)(
                    self.cx.ftlc.raw(),
                    self.ftlc_fn,
                    self.cur_bb,
                    call_ret_ty as u8,
                    fp,
                    call_args.as_ptr(),
                    call_args.len(),
                    indirect_stack_mask,
                    indirect_even_mask,
                    abi.sret_in_x8 as std::ffi::c_int,
                )
            }
        } else {
            let fp = indirect_ptr.unwrap();
            unsafe {
                (self.api.emit_call_indirect_stack)(
                    self.cx.ftlc.raw(),
                    self.ftlc_fn,
                    self.cur_bb,
                    call_ret_ty as u8,
                    fp,
                    call_args.as_ptr(),
                    call_args.len(),
                    indirect_stack_mask,
                )
            }
        };

        let unwind = self.normalize_unwind(unwind);
        let has_invoke = self.cx.unwind_enabled
            && matches!(unwind, UnwindAction::Cleanup(_) | UnwindAction::Terminate(_));
        let post_call_bb = if has_invoke {
            Some(unsafe { (self.api.func_add_block)(self.ftlc_fn) })
        } else {
            None
        };

        let pair_hi = if let RetAbi::Pair(_, tb) = abi.ret {
            let hi_ty = match tb {
                FtlcTy::I8 | FtlcTy::I16 => FtlcTy::I32,
                other => other,
            };
            Some(unsafe { (self.api.emit_call_hi)(self.ftlc_fn, self.cur_bb, hi_ty as u8, call_inst) })
        } else {
            None
        };
        let multi_hi: Vec<*mut FtlcInst> = if let RetAbi::Multi(ts, count) = abi.ret {
            let mut v = Vec::with_capacity((count as usize).saturating_sub(1));
            for k in 1..(count as usize) {
                v.push(unsafe {
                    (self.api.emit_call_ret_reg)(self.ftlc_fn, self.cur_bb, ts[k] as u8, call_inst, k as u32)
                });
            }
            v
        } else {
            Vec::new()
        };

        if let Some(pbb) = post_call_bb {
            self.emit_invoke_edge(call_inst, pbb, unwind);
            self.cur_bb = pbb;
        }

        match abi.ret {
            RetAbi::Void | RetAbi::Indirect => {}
            RetAbi::Direct(rt) => {
                let rv = if matches!(rt, FtlcTy::I8 | FtlcTy::I16) {
                    self.coerce_int(call_inst, FtlcTy::I32, rt, false)
                } else {
                    call_inst
                };
                self.store_val_to_ptr(dst_ref.ptr, dst_ref.layout, Val::Scalar(rv, rt));
            }
            RetAbi::Pair(ta, tb) => {
                let hi = pair_hi.unwrap();
                let lo_v = if matches!(ta, FtlcTy::I8 | FtlcTy::I16) {
                    self.coerce_int(call_inst, FtlcTy::I32, ta, false)
                } else {
                    call_inst
                };
                let hi_v = if matches!(tb, FtlcTy::I8 | FtlcTy::I16) {
                    self.coerce_int(hi, FtlcTy::I32, tb, false)
                } else {
                    hi
                };
                self.store_val_to_ptr(dst_ref.ptr, dst_ref.layout, Val::Pair(lo_v, ta, hi_v, tb));
            }
            RetAbi::Multi(ts, count) => {
                let base_align = dst_ref.layout.align.bytes().max(1) as u32;
                let mut off = 0i64;
                for k in 0..(count as usize) {
                    let t = ts[k];
                    let sz = ty_byte_size(t);
                    let v = if k == 0 { call_inst } else { multi_hi[k - 1] };
                    let ep = self.emit_ptr_add(dst_ref.ptr, off);
                    self.emit_store(t, ep, v, base_align.min(sz));
                    off += sz as i64;
                }
            }
        }

        if let Some(t) = target {
            let tbb = self.bb_map[t.as_usize()];
            unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, tbb) };
        } else {
            unsafe { (self.api.emit_unreachable)(self.ftlc_fn, self.cur_bb) };
        }
    }

    fn try_lower_intrinsic(
        &mut self,
        name: &str,
        substs: ty::GenericArgs<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        dst: PlaceRef<'tcx>,
        dst_place: Place<'tcx>,
    ) -> bool {
        if self.try_lower_atomic_or_simd_intrinsic(name, substs, args, dst, dst_place) {
            return true;
        }
        match name {
            "likely" | "unlikely" | "black_box" => {
                let (v, _) = self.lower_operand(&args[0].node);
                self.store_val_to_ptr(dst.ptr, dst.layout, v);
                true
            }
            "cold_path" => {
                if self.cur_bb != self.bb_map[0] {
                    unsafe { (self.api.block_set_cold)(self.cur_bb, 1) };
                }
                true
            }
            "assume" | "assert_inhabited" | "assert_zero_valid" | "assert_mem_uninitialized_valid" => true,
            "abort" | "abort_immediate" => {
                let f = self.cx.get_abort_fn();
                unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, FtlcTy::None as u8, std::ptr::null(), 0) };
                true
            }
            "catch_unwind" => {
                let (fv, fl) = self.lower_operand(&args[0].node);
                let (fp, _) = self.val_as_scalar(fv, fl);
                let (dv, dl) = self.lower_operand(&args[1].node);
                let (dp, _) = self.val_as_scalar(dv, dl);
                if self.cx.unwind_enabled && args.len() >= 3 {
                    let (cv, cl) = self.lower_operand(&args[2].node);
                    let (cp, _) = self.val_as_scalar(cv, cl);
                    // Store data & catch_fn in entry allocas so they are 100% preserved at landing pad entry.
                    let data_slot = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, 8, 8) };
                    let catch_slot = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, 8, 8) };
                    self.emit_store(FtlcTy::I64, data_slot, dp, 8);
                    self.emit_store(FtlcTy::I64, catch_slot, cp, 8);

                    let call_args = [dp];
                    let ci = unsafe {
                        (self.api.emit_call_indirect)(
                            self.cx.ftlc.raw(),
                            self.ftlc_fn,
                            self.cur_bb,
                            FtlcTy::None as u8,
                            fp,
                            call_args.as_ptr(),
                            1,
                        )
                    };
                    let ok_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                    let catch_lp_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                    let join_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                    unsafe {
                        (self.api.block_set_handler)(catch_lp_bb);
                        (self.api.func_add_eh_edge)(self.ftlc_fn, ci, catch_lp_bb, 1);
                        let chk = (self.api.emit_eh_edge_check)(self.ftlc_fn, self.cur_bb);
                        (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, chk, catch_lp_bb, ok_bb);
                    }

                    // Normal return path: store 0i32
                    self.cur_bb = ok_bb;
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.emit_const(FtlcTy::I32, 0), FtlcTy::I32));
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, join_bb) };

                    // Catch landing pad: call catch_fn(data, exc_ptr), store 1i32
                    self.cur_bb = catch_lp_bb;
                    let exc = unsafe { (self.api.emit_eh_exc_ptr)(self.ftlc_fn, catch_lp_bb) };
                    let saved_dp = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, data_slot, 8);
                    let saved_cp = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, catch_slot, 8);
                    let catch_args = [saved_dp, exc];
                    unsafe {
                        (self.api.emit_call_indirect)(
                            self.cx.ftlc.raw(),
                            self.ftlc_fn,
                            self.cur_bb,
                            FtlcTy::None as u8,
                            saved_cp,
                            catch_args.as_ptr(),
                            2,
                        );
                    }
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.emit_const(FtlcTy::I32, 1), FtlcTy::I32));
                    unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, join_bb) };

                    self.cur_bb = join_bb;
                    return true;
                }
                let call_args = [dp];
                unsafe {
                    (self.api.emit_call_indirect)(
                        self.cx.ftlc.raw(),
                        self.ftlc_fn,
                        self.cur_bb,
                        FtlcTy::None as u8,
                        fp,
                        call_args.as_ptr(),
                        1,
                    );
                }
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.emit_const(FtlcTy::I32, 0), FtlcTy::I32));
                true
            }
            "unreachable" => true,
            "is_val_statically_known" => {
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.emit_const(FtlcTy::I8, 0), FtlcTy::I8));
                true
            }
            "integer_min" | "integer_max" => {
                let is_max = name == "integer_max";
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let cmp_op = if is_max { MirBinOp::Gt } else { MirBinOp::Lt };
                let cmp_v = if abi::layout_is_i128(al) {
                    self.lower_i128_binop(cmp_op, av, al, bv, bl, self.cx.layout_of(self.cx.tcx.types.bool))
                } else {
                    self.lower_binop(cmp_op, av, al, bv, bl, self.cx.layout_of(self.cx.tcx.types.bool))
                };
                let (c, ct) = self.val_as_scalar(cmp_v, self.cx.layout_of(self.cx.tcx.types.bool));
                let c32 = self.coerce_int(c, ct, FtlcTy::I32, false);
                if abi::layout_is_i128(al) {
                    let (alo, ahi) = self.val_as_i128(av, al);
                    let (blo, bhi) = self.val_as_i128(bv, bl);
                    let rlo = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, c32, alo, blo) };
                    let rhi = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, c32, ahi, bhi) };
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(rlo, FtlcTy::I64, rhi, FtlcTy::I64));
                } else {
                    let (a, at) = self.val_as_scalar(av, al);
                    let (b, bt) = self.val_as_scalar(bv, bl);
                    let bw = self.coerce_int(b, bt, at, ty_is_signed(al.ty));
                    let sel_ty = if matches!(at, FtlcTy::I8 | FtlcTy::I16) { FtlcTy::I32 } else { at };
                    let aw = self.coerce_int(a, at, sel_ty, false);
                    let bw2 = self.coerce_int(bw, at, sel_ty, false);
                    let r = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, sel_ty as u8, c32, aw, bw2) };
                    let rf = self.coerce_int(r, sel_ty, at, false);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(rf, at));
                }
                true
            }
            "select_unpredictable" => {
                let (cv, cl) = self.lower_operand(&args[0].node);
                let (c, ct) = self.val_as_scalar(cv, cl);
                let c32 = self.coerce_int(c, ct, FtlcTy::I32, false);
                let (tv, tl) = self.lower_operand(&args[1].node);
                let (fv, fl) = self.lower_operand(&args[2].node);
                if tl.is_zst() {
                    return true;
                }
                match (tv, fv) {
                    (Val::Zst, Val::Zst) => {}
                    (Val::Pair(ta, tta, tb, ttb), Val::Pair(fa, _, fb, _)) => {
                        let sel_half = |a: *mut FtlcInst, b: *mut FtlcInst, st: FtlcTy| {
                            let wt = if matches!(st, FtlcTy::I8 | FtlcTy::I16) { FtlcTy::I32 } else { st };
                            let aw = if wt != st { self.coerce_int(a, st, wt, false) } else { a };
                            let bw = if wt != st { self.coerce_int(b, st, wt, false) } else { b };
                            let r = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, wt as u8, c32, aw, bw) };
                            if wt != st { self.coerce_int(r, wt, st, false) } else { r }
                        };
                        let sa = sel_half(ta, fa, tta);
                        let sb = sel_half(tb, fb, ttb);
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(sa, tta, sb, ttb));
                    }
                    _ if abi::layout_scalar_ty(tl).is_some() => {
                        let st = abi::layout_scalar_ty(tl).unwrap();
                        let (a, _) = self.val_as_scalar(tv, tl);
                        let (b, _) = self.val_as_scalar(fv, fl);
                        let sel_ty = if matches!(st, FtlcTy::I8 | FtlcTy::I16) { FtlcTy::I32 } else { st };
                        let aw = if sel_ty != st { self.coerce_int(a, st, sel_ty, false) } else { a };
                        let bw = if sel_ty != st { self.coerce_int(b, st, sel_ty, false) } else { b };
                        let r = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, sel_ty as u8, c32, aw, bw) };
                        let rf = if sel_ty != st { self.coerce_int(r, sel_ty, st, false) } else { r };
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(rf, st));
                    }
                    _ => {
                        let tp = self.val_as_ptr(tv, tl);
                        let fp = self.val_as_ptr(fv, fl);
                        let p = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, c32, tp, fp) };
                        self.emit_memcopy(
                            dst.ptr, p,
                            dst.layout.size.bytes() as i64, dst.layout.align.bytes().max(1) as u32,
                        );
                    }
                }
                true
            }
            "caller_location" => {
                let val = if let Some(loc) = self.caller_location {
                    Val::Scalar(loc, FtlcTy::I64)
                } else {
                    let cv = self.cx.tcx.span_as_caller_location(self.mir.span);
                    self.lower_const_value(cv, dst.layout)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, val);
                true
            }
            "size_of" => {
                let ty = substs.type_at(0);
                let sz = self.cx.layout_of(ty).size.bytes() as i64;
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.emit_const(FtlcTy::I64, sz), FtlcTy::I64));
                true
            }
            "min_align_of" | "align_of" => {
                let ty = substs.type_at(0);
                let al = self.cx.layout_of(ty).align.bytes() as i64;
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.emit_const(FtlcTy::I64, al), FtlcTy::I64));
                true
            }
            "size_of_val" => {
                let ty = substs.type_at(0);
                let layout = self.cx.layout_of(ty);
                let sz_inst = if layout.is_sized() {
                    self.emit_const(FtlcTy::I64, layout.size.bytes() as i64)
                } else {
                    let (pv, _) = self.lower_operand(&args[0].node);
                    let meta = match pv {
                        Val::Pair(_, _, m, _) => m,
                        _ => self.emit_const(FtlcTy::I64, 0),
                    };
                    self.unsized_size_and_align(ty, layout, meta).0
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(sz_inst, FtlcTy::I64));
                true
            }
            "align_of_val" | "min_align_of_val" => {
                let ty = substs.type_at(0);
                let layout = self.cx.layout_of(ty);
                let al_inst = if layout.is_sized() {
                    self.emit_const(FtlcTy::I64, layout.align.bytes() as i64)
                } else {
                    let (pv, _) = self.lower_operand(&args[0].node);
                    let meta = match pv {
                        Val::Pair(_, _, m, _) => m,
                        _ => self.emit_const(FtlcTy::I64, 0),
                    };
                    self.unsized_size_and_align(ty, layout, meta).1
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(al_inst, FtlcTy::I64));
                true
            }
            "arith_offset" => {
                let (pv, pl) = self.lower_operand(&args[0].node);
                let (ov, ol) = self.lower_operand(&args[1].node);
                let (p, _) = self.val_as_scalar(pv, pl);
                let (o, ot) = self.val_as_scalar(ov, ol);
                let o64 = self.coerce_int(o, ot, FtlcTy::I64, true);
                let esz = self.cx.layout_of(substs.type_at(0)).size.bytes() as i64;
                let byte_off = if esz == 1 {
                    o64
                } else {
                    self.emit_binop(BinOp::Mul, FtlcTy::I64, o64, self.emit_const(FtlcTy::I64, esz))
                };
                let res = self.emit_binop(BinOp::Add, FtlcTy::I64, p, byte_off);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I64));
                true
            }
            "ptr_mask" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ap, _) = self.val_as_scalar(av, al);
                let (mv, mt) = self.val_as_scalar(bv, bl);
                let m64 = self.coerce_int(mv, mt, FtlcTy::I64, false);
                let res = self.emit_binop(BinOp::And, FtlcTy::I64, ap, m64);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I64));
                true
            }
            "ptr_offset_from" | "ptr_offset_from_unsigned" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ap, _) = self.val_as_scalar(av, al);
                let (bp, _) = self.val_as_scalar(bv, bl);
                let diff = self.emit_binop(BinOp::Sub, FtlcTy::I64, ap, bp);
                let esz = self.cx.layout_of(substs.type_at(0)).size.bytes() as i64;
                let res = if esz <= 1 {
                    diff
                } else {
                    let div_op = if name == "ptr_offset_from_unsigned" { BinOp::UDiv } else { BinOp::SDiv };
                    self.emit_binop(div_op, FtlcTy::I64, diff, self.emit_const(FtlcTy::I64, esz))
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I64));
                true
            }
            "saturating_add" | "saturating_sub" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let signed = ty_is_signed(al.ty);
                let is_add = name == "saturating_add";
                if abi::layout_is_i128(al) {
                    let (alo, ahi) = self.val_as_i128(av, al);
                    let (blo, bhi) = self.val_as_i128(bv, bl);
                    let (rlo, rhi, ovf) = if is_add {
                        let lo = self.emit_binop(BinOp::Add, FtlcTy::I64, alo, blo);
                        let carry32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, lo, alo);
                        let carry = self.coerce_int(carry32, FtlcTy::I32, FtlcTy::I64, false);
                        let hi1 = self.emit_binop(BinOp::Add, FtlcTy::I64, ahi, bhi);
                        let hi = self.emit_binop(BinOp::Add, FtlcTy::I64, hi1, carry);
                        let ovf = if !signed {
                            let c1 = self.emit_binop(BinOp::Ult, FtlcTy::I32, hi1, ahi);
                            let c2 = self.emit_binop(BinOp::Ult, FtlcTy::I32, hi, hi1);
                            self.emit_binop(BinOp::Or, FtlcTy::I32, c1, c2)
                        } else {
                            let x1 = self.emit_binop(BinOp::Xor, FtlcTy::I64, hi, ahi);
                            let x2 = self.emit_binop(BinOp::Xor, FtlcTy::I64, hi, bhi);
                            let a = self.emit_binop(BinOp::And, FtlcTy::I64, x1, x2);
                            self.emit_binop(BinOp::Slt, FtlcTy::I32, a, self.emit_const(FtlcTy::I64, 0))
                        };
                        (lo, hi, ovf)
                    } else {
                        let lo = self.emit_binop(BinOp::Sub, FtlcTy::I64, alo, blo);
                        let borrow32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, alo, blo);
                        let borrow = self.coerce_int(borrow32, FtlcTy::I32, FtlcTy::I64, false);
                        let hi1 = self.emit_binop(BinOp::Sub, FtlcTy::I64, ahi, bhi);
                        let hi = self.emit_binop(BinOp::Sub, FtlcTy::I64, hi1, borrow);
                        let ovf = if !signed {
                            let b1 = self.emit_binop(BinOp::Ult, FtlcTy::I32, ahi, bhi);
                            let b2 = self.emit_binop(BinOp::Ult, FtlcTy::I32, hi1, borrow);
                            self.emit_binop(BinOp::Or, FtlcTy::I32, b1, b2)
                        } else {
                            let x1 = self.emit_binop(BinOp::Xor, FtlcTy::I64, ahi, bhi);
                            let x2 = self.emit_binop(BinOp::Xor, FtlcTy::I64, ahi, hi);
                            let a = self.emit_binop(BinOp::And, FtlcTy::I64, x1, x2);
                            self.emit_binop(BinOp::Slt, FtlcTy::I32, a, self.emit_const(FtlcTy::I64, 0))
                        };
                        (lo, hi, ovf)
                    };
                    let (sat_lo, sat_hi) = if !signed {
                        if is_add {
                            (self.emit_const(FtlcTy::I64, -1), self.emit_const(FtlcTy::I64, -1))
                        } else {
                            (self.emit_const(FtlcTy::I64, 0), self.emit_const(FtlcTy::I64, 0))
                        }
                    } else {
                        let is_neg = self.emit_binop(BinOp::Slt, FtlcTy::I32, ahi, self.emit_const(FtlcTy::I64, 0));
                        let sl = unsafe {
                            (self.api.emit_select)(
                                self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_neg,
                                self.emit_const(FtlcTy::I64, 0), self.emit_const(FtlcTy::I64, -1),
                            )
                        };
                        let sh = unsafe {
                            (self.api.emit_select)(
                                self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_neg,
                                self.emit_const(FtlcTy::I64, i64::MIN), self.emit_const(FtlcTy::I64, i64::MAX),
                            )
                        };
                        (sl, sh)
                    };
                    let flo = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ovf, sat_lo, rlo) };
                    let fhi = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ovf, sat_hi, rhi) };
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(flo, FtlcTy::I64, fhi, FtlcTy::I64));
                    return true;
                }
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                let bi_c = self.coerce_int(bi, bt, at, signed);
                let (bop, okind) = match (is_add, signed) {
                    (true, true) => (BinOp::Add, OvfKind::AddSigned),
                    (true, false) => (BinOp::Add, OvfKind::AddUnsigned),
                    (false, true) => (BinOp::Sub, OvfKind::SubSigned),
                    (false, false) => (BinOp::Sub, OvfKind::SubUnsigned),
                };
                let (raw, ovf) = self.emit_checked_int_binop(bop, okind, at, signed, ai, bi_c);
                let bits = ty_byte_size(at) * 8;
                let sat_val = if !signed {
                    let clamp = if is_add {
                        if bits == 64 { -1i64 } else { (1i64 << bits) - 1 }
                    } else {
                        0i64
                    };
                    self.emit_const(at, clamp)
                } else {
                    let max_v = if bits == 64 { i64::MAX } else { (1i64 << (bits - 1)) - 1 };
                    let min_v = if bits == 64 { i64::MIN } else { -(1i64 << (bits - 1)) };
                    let (cmp_a, cmp_ty) = if matches!(at, FtlcTy::I8 | FtlcTy::I16) {
                        (self.coerce_int(ai, at, FtlcTy::I32, true), FtlcTy::I32)
                    } else {
                        (ai, at)
                    };
                    let zero = self.emit_const(cmp_ty, 0);
                    let is_neg = self.emit_binop(BinOp::Slt, FtlcTy::I32, cmp_a, zero);
                    let max_c = self.emit_const(at, max_v);
                    let min_c = self.emit_const(at, min_v);
                    unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, at as u8, is_neg, min_c, max_c) }
                };
                let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, at as u8, ovf, sat_val, raw) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "disjoint_bitor" => self.lower_int_intr_binop(BinOp::Or, args, dst),
            "unchecked_div" | "exact_div" => {
                let signed = ty_is_signed(substs.type_at(0));
                self.lower_int_intr_binop(if signed { BinOp::SDiv } else { BinOp::UDiv }, args, dst)
            }
            "unchecked_rem" => {
                let signed = ty_is_signed(substs.type_at(0));
                self.lower_int_intr_binop(if signed { BinOp::SRem } else { BinOp::URem }, args, dst)
            }
            "unchecked_shl" => self.lower_int_intr_binop(BinOp::Shl, args, dst),
            "unchecked_shr" => {
                let signed = ty_is_signed(substs.type_at(0));
                self.lower_int_intr_binop(if signed { BinOp::Sar } else { BinOp::Shr }, args, dst)
            }
            "unchecked_funnel_shl" | "unchecked_funnel_shr" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (sv, sl) = self.lower_operand(&args[2].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                let (si, st) = self.val_as_scalar(sv, sl);
                let bits = (ty_byte_size(at) * 8) as i64;
                let a64 = self.coerce_int(ai, at, FtlcTy::I64, false);
                let b64 = self.coerce_int(bi, bt, FtlcTy::I64, false);
                let s64 = self.coerce_int(si, st, FtlcTy::I64, false);
                let s_mask = self.emit_binop(BinOp::And, FtlcTy::I64, s64, self.emit_const(FtlcTy::I64, bits - 1));
                let is_zero = self.emit_binop(BinOp::Eq, FtlcTy::I32, s_mask, self.emit_const(FtlcTy::I64, 0));
                let inv = self.emit_binop(BinOp::Sub, FtlcTy::I64, self.emit_const(FtlcTy::I64, bits), s_mask);
                let res64 = if name == "unchecked_funnel_shl" {
                    let hi = self.emit_binop(BinOp::Shl, FtlcTy::I64, a64, s_mask);
                    let lo = self.emit_binop(BinOp::Shr, FtlcTy::I64, b64, inv);
                    let comb = self.emit_binop(BinOp::Or, FtlcTy::I64, hi, lo);
                    unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_zero, a64, comb) }
                } else {
                    let lo = self.emit_binop(BinOp::Shr, FtlcTy::I64, b64, s_mask);
                    let hi = self.emit_binop(BinOp::Shl, FtlcTy::I64, a64, inv);
                    let comb = self.emit_binop(BinOp::Or, FtlcTy::I64, hi, lo);
                    unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_zero, b64, comb) }
                };
                let res = self.coerce_int(res64, FtlcTy::I64, at, false);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "three_way_compare" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let res = if abi::layout_is_i128(al) {
                    self.lower_i128_binop(MirBinOp::Cmp, av, al, bv, bl, dst.layout)
                } else {
                    self.lower_binop(MirBinOp::Cmp, av, al, bv, bl, dst.layout)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, res);
                true
            }
            "typed_swap_nonoverlapping" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ap, _) = self.val_as_scalar(av, al);
                let (bp, _) = self.val_as_scalar(bv, bl);
                let elem_layout = self.cx.layout_of(substs.type_at(0));
                let sz = elem_layout.size.bytes() as i64;
                let align = elem_layout.align.bytes().max(1) as u32;
                if sz > 0 {
                    let tmp = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, sz, align) };
                    self.emit_memcopy(tmp, ap, sz, align);
                    self.emit_memcopy(ap, bp, sz, align);
                    self.emit_memcopy(bp, tmp, sz, align);
                }
                true
            }
            "vtable_size" => {
                let (pv, pl) = self.lower_operand(&args[0].node);
                let (vt, _) = self.val_as_scalar(pv, pl);
                let sz = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(vt, 8), 8);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(sz, FtlcTy::I64));
                true
            }
            "vtable_align" => {
                let (pv, pl) = self.lower_operand(&args[0].node);
                let (vt, _) = self.val_as_scalar(pv, pl);
                let al = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(vt, 16), 8);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(al, FtlcTy::I64));
                true
            }
            "ptr_guaranteed_cmp" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ap, _) = self.val_as_scalar(av, al);
                let (bp, _) = self.val_as_scalar(bv, bl);
                let eq = self.emit_binop(BinOp::Eq, FtlcTy::I32, ap, bp);
                let res = self.coerce_int(eq, FtlcTy::I32, FtlcTy::I8, false);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I8));
                true
            }
            "carrying_mul_add" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (cv, cl) = self.lower_operand(&args[2].node);
                let (dv, dl) = self.lower_operand(&args[3].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                let (ci, ct) = self.val_as_scalar(cv, cl);
                let (di, dt) = self.val_as_scalar(dv, dl);
                let signed = ty_is_signed(al.ty);
                let bits = ty_byte_size(at) * 8;
                if bits < 64 {
                    let a64 = self.coerce_int(ai, at, FtlcTy::I64, signed);
                    let b64 = self.coerce_int(bi, bt, FtlcTy::I64, signed);
                    let c64 = self.coerce_int(ci, ct, FtlcTy::I64, signed);
                    let d64 = self.coerce_int(di, dt, FtlcTy::I64, signed);
                    let prod = self.emit_binop(BinOp::Mul, FtlcTy::I64, a64, b64);
                    let s1 = self.emit_binop(BinOp::Add, FtlcTy::I64, prod, c64);
                    let sum = self.emit_binop(BinOp::Add, FtlcTy::I64, s1, d64);
                    let lo = self.coerce_int(sum, FtlcTy::I64, at, false);
                    let hi_sh = self.emit_binop(if signed { BinOp::Sar } else { BinOp::Shr }, FtlcTy::I64, sum, self.emit_const(FtlcTy::I64, bits as i64));
                    let hi = self.coerce_int(hi_sh, FtlcTy::I64, at, false);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(lo, at, hi, at));
                } else {
                    // 64-bit carrying_mul_add: a * b + c + d -> (lo, hi)
                    let plo = self.emit_binop(BinOp::Mul, FtlcTy::I64, ai, bi);
                    let phi = self.emit_binop(if signed { BinOp::MulHS } else { BinOp::MulHU }, FtlcTy::I64, ai, bi);
                    let s1 = self.emit_binop(BinOp::Add, FtlcTy::I64, plo, ci);
                    let carry1 = self.coerce_int(self.emit_binop(BinOp::Ult, FtlcTy::I32, s1, plo), FtlcTy::I32, FtlcTy::I64, false);
                    let c_ext = if signed { self.emit_binop(BinOp::Sar, FtlcTy::I64, ci, self.emit_const(FtlcTy::I64, 63)) } else { self.emit_const(FtlcTy::I64, 0) };
                    let h1 = self.emit_binop(BinOp::Add, FtlcTy::I64, self.emit_binop(BinOp::Add, FtlcTy::I64, phi, c_ext), carry1);
                    let s2 = self.emit_binop(BinOp::Add, FtlcTy::I64, s1, di);
                    let carry2 = self.coerce_int(self.emit_binop(BinOp::Ult, FtlcTy::I32, s2, s1), FtlcTy::I32, FtlcTy::I64, false);
                    let d_ext = if signed { self.emit_binop(BinOp::Sar, FtlcTy::I64, di, self.emit_const(FtlcTy::I64, 63)) } else { self.emit_const(FtlcTy::I64, 0) };
                    let h2 = self.emit_binop(BinOp::Add, FtlcTy::I64, self.emit_binop(BinOp::Add, FtlcTy::I64, h1, d_ext), carry2);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(s2, FtlcTy::I64, h2, FtlcTy::I64));
                }
                true
            }
            "compare_bytes" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ap, _) = self.val_as_scalar(av, al);
                let (bp, _) = self.val_as_scalar(bv, bl);
                if let Some(n) = self.cx.eval_const_int_operand(self.instance, &args[2].node) {
                    let inline_res = match n {
                        0 => Some(self.emit_const(FtlcTy::I32, 0)),
                        1 => {
                            let a = self.emit_load(FtlcTy::I32, FtlcTy::I8, false, ap, 1);
                            let b = self.emit_load(FtlcTy::I32, FtlcTy::I8, false, bp, 1);
                            Some(self.emit_binop(BinOp::Sub, FtlcTy::I32, a, b))
                        }
                        2 => {
                            let a = self.emit_load(FtlcTy::I32, FtlcTy::I16, false, ap, 1);
                            let b = self.emit_load(FtlcTy::I32, FtlcTy::I16, false, bp, 1);
                            let c8 = self.emit_const(FtlcTy::I32, 8);
                            let cff = self.emit_const(FtlcTy::I32, 0xFF);
                            let asw = self.emit_binop(
                                BinOp::Or,
                                FtlcTy::I32,
                                self.emit_binop(BinOp::Shl, FtlcTy::I32, self.emit_binop(BinOp::And, FtlcTy::I32, a, cff), c8),
                                self.emit_binop(BinOp::Shr, FtlcTy::I32, a, c8),
                            );
                            let bsw = self.emit_binop(
                                BinOp::Or,
                                FtlcTy::I32,
                                self.emit_binop(BinOp::Shl, FtlcTy::I32, self.emit_binop(BinOp::And, FtlcTy::I32, b, cff), c8),
                                self.emit_binop(BinOp::Shr, FtlcTy::I32, b, c8),
                            );
                            Some(self.emit_binop(BinOp::Sub, FtlcTy::I32, asw, bsw))
                        }
                        4 => {
                            let a = self.emit_unop(UnOp::Bswap, FtlcTy::I32, self.emit_load(FtlcTy::I32, FtlcTy::I32, false, ap, 1));
                            let b = self.emit_unop(UnOp::Bswap, FtlcTy::I32, self.emit_load(FtlcTy::I32, FtlcTy::I32, false, bp, 1));
                            let gt = self.emit_binop(BinOp::Ugt, FtlcTy::I32, a, b);
                            let lt = self.emit_binop(BinOp::Ult, FtlcTy::I32, a, b);
                            Some(self.emit_binop(BinOp::Sub, FtlcTy::I32, gt, lt))
                        }
                        8 => {
                            let a = self.emit_unop(UnOp::Bswap, FtlcTy::I64, self.emit_load(FtlcTy::I64, FtlcTy::I64, false, ap, 1));
                            let b = self.emit_unop(UnOp::Bswap, FtlcTy::I64, self.emit_load(FtlcTy::I64, FtlcTy::I64, false, bp, 1));
                            let gt = self.emit_binop(BinOp::Ugt, FtlcTy::I32, a, b);
                            let lt = self.emit_binop(BinOp::Ult, FtlcTy::I32, a, b);
                            Some(self.emit_binop(BinOp::Sub, FtlcTy::I32, gt, lt))
                        }
                        _ => None,
                    };
                    if let Some(res) = inline_res {
                        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I32));
                        return true;
                    }
                }
                let (nv, nl) = self.lower_operand(&args[2].node);
                let (ni, nt) = self.val_as_scalar(nv, nl);
                let n64 = self.coerce_int(ni, nt, FtlcTy::I64, false);
                let f = self.cx.get_or_declare_extern_c("memcmp", FtlcTy::I32, &[FtlcTy::I64, FtlcTy::I64, FtlcTy::I64]);
                let res = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, FtlcTy::I32 as u8, [ap, bp, n64].as_ptr(), 3) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I32));
                true
            }
            "raw_eq" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ap, _) = self.val_as_scalar(av, al);
                let (bp, _) = self.val_as_scalar(bv, bl);
                let sz = self.cx.layout_of(substs.type_at(0)).size.bytes() as i64;
                let res32 = match sz {
                    0 => self.emit_const(FtlcTy::I32, 1),
                    1 => {
                        let a = self.emit_load(FtlcTy::I32, FtlcTy::I8, false, ap, 1);
                        let b = self.emit_load(FtlcTy::I32, FtlcTy::I8, false, bp, 1);
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, a, b)
                    }
                    2 => {
                        let a = self.emit_load(FtlcTy::I32, FtlcTy::I16, false, ap, 1);
                        let b = self.emit_load(FtlcTy::I32, FtlcTy::I16, false, bp, 1);
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, a, b)
                    }
                    4 => {
                        let a = self.emit_load(FtlcTy::I32, FtlcTy::I32, false, ap, 1);
                        let b = self.emit_load(FtlcTy::I32, FtlcTy::I32, false, bp, 1);
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, a, b)
                    }
                    8 => {
                        let a = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, ap, 1);
                        let b = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, bp, 1);
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, a, b)
                    }
                    16 => {
                        let a0 = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, ap, 1);
                        let b0 = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, bp, 1);
                        let a1 = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(ap, 8), 1);
                        let b1 = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(bp, 8), 1);
                        let d0 = self.emit_binop(BinOp::Xor, FtlcTy::I64, a0, b0);
                        let d1 = self.emit_binop(BinOp::Xor, FtlcTy::I64, a1, b1);
                        let any = self.emit_binop(BinOp::Or, FtlcTy::I64, d0, d1);
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, any, self.emit_const(FtlcTy::I64, 0))
                    }
                    _ => {
                        let f = self.cx.get_or_declare_extern_c("memcmp", FtlcTy::I32, &[FtlcTy::I64, FtlcTy::I64, FtlcTy::I64]);
                        let sz_c = self.emit_const(FtlcTy::I64, sz);
                        let cmp = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, FtlcTy::I32 as u8, [ap, bp, sz_c].as_ptr(), 3) };
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, cmp, self.emit_const(FtlcTy::I32, 0))
                    }
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res32, FtlcTy::I32));
                true
            }
            "transmute" | "transmute_unchecked" => {
                let (v, src_l) = self.lower_operand(&args[0].node);
                let res = self.lower_cast(CastKind::Transmute, v, src_l, dst.layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, res);
                true
            }
            "sqrtf64" | "sqrtf32" => {
                let (v, l) = self.lower_operand(&args[0].node);
                let (vi, vt) = self.val_as_scalar(v, l);
                let res = self.emit_unop(UnOp::FSqrt, vt, vi);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                true
            }
            "fabsf64" | "fabsf32" => {
                let (v, l) = self.lower_operand(&args[0].node);
                let (vi, vt) = self.val_as_scalar(v, l);
                let res = self.emit_unop(UnOp::FAbs, vt, vi);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                true
            }
            "minnumf64" | "minnumf32" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let res = self.emit_binop(BinOp::FMin, at, ai, bi);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "maxnumf64" | "maxnumf32" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let res = self.emit_binop(BinOp::FMax, at, ai, bi);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "copysignf64" | "copysignf32" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let res = self.emit_binop(BinOp::FCopySign, at, ai, bi);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "minimumf64" | "minimumf32" | "maximumf64" | "maximumf32" => {
                let is_min = name.starts_with("minimum");
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let it = if at == FtlcTy::F32 { FtlcTy::I32 } else { FtlcTy::I64 };
                let a_nan = self.emit_binop(BinOp::FNe, FtlcTy::I32, ai, ai);
                let b_nan = self.emit_binop(BinOp::FNe, FtlcTy::I32, bi, bi);
                let any_nan = self.emit_binop(BinOp::Or, FtlcTy::I32, a_nan, b_nan);
                let nan_val = self.emit_binop(BinOp::FAdd, at, ai, bi);
                let a_bits = self.emit_unop(UnOp::Bitcast, it, ai);
                let b_bits = self.emit_unop(UnOp::Bitcast, it, bi);
                let eq_bits = self.emit_binop(if is_min { BinOp::Or } else { BinOp::And }, it, a_bits, b_bits);
                let eq_val = self.emit_unop(UnOp::Bitcast, at, eq_bits);
                let a_wins = self.emit_binop(if is_min { BinOp::FLt } else { BinOp::FGt }, FtlcTy::I32, ai, bi);
                let b_wins = self.emit_binop(if is_min { BinOp::FLt } else { BinOp::FGt }, FtlcTy::I32, bi, ai);
                let s1 = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, at as u8, b_wins, bi, eq_val) };
                let s2 = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, at as u8, a_wins, ai, s1) };
                let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, at as u8, any_nan, nan_val, s2) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "floorf32" | "floorf64" | "ceilf32" | "ceilf64" | "truncf32" | "truncf64"
            | "roundf32" | "roundf64" | "round_ties_even_f32" | "round_ties_even_f64"
            | "sinf32" | "sinf64" | "cosf32" | "cosf64"
            | "expf32" | "expf64" | "exp2f32" | "exp2f64"
            | "logf32" | "logf64" | "log2f32" | "log2f64" | "log10f32" | "log10f64" => {
                let is_f32 = name.ends_with("f32");
                let ft = if is_f32 { FtlcTy::F32 } else { FtlcTy::F64 };
                let (v, l) = self.lower_operand(&args[0].node);
                let (vi, _) = self.val_as_scalar(v, l);
                let res = if (self.cx.has_avx2 || self.cx.is_aarch64)
                    && matches!(
                        name,
                        "floorf32"
                            | "floorf64"
                            | "ceilf32"
                            | "ceilf64"
                            | "truncf32"
                            | "truncf64"
                            | "roundf32"
                            | "roundf64"
                            | "round_ties_even_f32"
                            | "round_ties_even_f64"
                    )
                {
                    match name {
                        "round_ties_even_f32" | "round_ties_even_f64" => unsafe {
                            (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 0x08, vi)
                        },
                        "floorf32" | "floorf64" => unsafe {
                            (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 0x09, vi)
                        },
                        "ceilf32" | "ceilf64" => unsafe {
                            (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 0x0A, vi)
                        },
                        "truncf32" | "truncf64" => unsafe {
                            (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 0x0B, vi)
                        },
                        "roundf32" | "roundf64" if self.cx.is_aarch64 => unsafe {
                            (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 16, vi)
                        },
                        "roundf32" | "roundf64" => {
                            let half_down = self.emit_fconst(
                                ft,
                                if is_f32 {
                                    f64::from(f32::from_bits(0x3eff_ffff))
                                } else {
                                    f64::from_bits(0x3fdf_ffff_ffff_ffff)
                                },
                            );
                            let signed_half = self.emit_binop(BinOp::FCopySign, ft, half_down, vi);
                            let sum = self.emit_binop(BinOp::FAdd, ft, vi, signed_half);
                            unsafe { (self.api.emit_fround)(self.ftlc_fn, self.cur_bb, ft as u8, 0x0B, sum) }
                        }
                        _ => unreachable!(),
                    }
                } else {
                    let cname = match name {
                        "floorf32" => "floorf", "floorf64" => "floor",
                        "ceilf32" => "ceilf", "ceilf64" => "ceil",
                        "truncf32" => "truncf", "truncf64" => "trunc",
                        "roundf32" => "roundf", "roundf64" => "round",
                        "round_ties_even_f32" => "rintf", "round_ties_even_f64" => "rint",
                        "sinf32" => "sinf", "sinf64" => "sin",
                        "cosf32" => "cosf", "cosf64" => "cos",
                        "expf32" => "expf", "expf64" => "exp",
                        "exp2f32" => "exp2f", "exp2f64" => "exp2",
                        "logf32" => "logf", "logf64" => "log",
                        "log2f32" => "log2f", "log2f64" => "log2",
                        "log10f32" => "log10f", "log10f64" => "log10",
                        _ => unreachable!(),
                    };
                    let f = self.cx.get_or_declare_extern_c(cname, ft, &[ft]);
                    unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, ft as u8, [vi].as_ptr(), 1) }
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, ft));
                true
            }
            "powf32" | "powf64" => {
                let ft = if name == "powf32" { FtlcTy::F32 } else { FtlcTy::F64 };
                let cname = if name == "powf32" { "powf" } else { "pow" };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, _) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let f = self.cx.get_or_declare_extern_c(cname, ft, &[ft, ft]);
                let res = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, ft as u8, [ai, bi].as_ptr(), 2) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, ft));
                true
            }
            "powif32" | "powif64" => {
                let ft = if name == "powif32" { FtlcTy::F32 } else { FtlcTy::F64 };
                let cname = if name == "powif32" { "powf" } else { "pow" };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, _) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                let b32 = self.coerce_int(bi, bt, FtlcTy::I32, true);
                let bf = self.emit_unop(UnOp::SIToF, ft, b32);
                let f = self.cx.get_or_declare_extern_c(cname, ft, &[ft, ft]);
                let res = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, ft as u8, [ai, bf].as_ptr(), 2) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, ft));
                true
            }
            "fmaf32" | "fmaf64" | "fmuladdf32" | "fmuladdf64" => {
                let ft = if name.ends_with("f32") { FtlcTy::F32 } else { FtlcTy::F64 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (cv, cl) = self.lower_operand(&args[2].node);
                let (ai, _) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let (ci, _) = self.val_as_scalar(cv, cl);
                let res = if name.starts_with("fma") {
                    let cname = if ft == FtlcTy::F32 { "fmaf" } else { "fma" };
                    let f = self.cx.get_or_declare_extern_c(cname, ft, &[ft, ft, ft]);
                    unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, ft as u8, [ai, bi, ci].as_ptr(), 3) }
                } else {
                    let prod = self.emit_binop(BinOp::FMul, ft, ai, bi);
                    self.emit_binop(BinOp::FAdd, ft, prod, ci)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, ft));
                true
            }
            "fadd_fast" | "fsub_fast" | "fmul_fast" | "fdiv_fast" | "frem_fast"
            | "fadd_algebraic" | "fsub_algebraic" | "fmul_algebraic" | "fdiv_algebraic" | "frem_algebraic" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, _) = self.val_as_scalar(bv, bl);
                let res = if name.starts_with("frem") {
                    let cname = if at == FtlcTy::F32 { "fmodf" } else { "fmod" };
                    let f = self.cx.get_or_declare_extern_c(cname, at, &[at, at]);
                    unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, at as u8, [ai, bi].as_ptr(), 2) }
                } else {
                    let bop = if name.starts_with("fadd") {
                        BinOp::FAdd
                    } else if name.starts_with("fsub") {
                        BinOp::FSub
                    } else if name.starts_with("fmul") {
                        BinOp::FMul
                    } else {
                        BinOp::FDiv
                    };
                    self.emit_binop(bop, at, ai, bi)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "float_to_int_unchecked" => {
                let (v, l) = self.lower_operand(&args[0].node);
                let res = self.lower_cast(CastKind::FloatToInt, v, l, dst.layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, res);
                true
            }
            "bswap" => {
                let (v, l) = self.lower_operand(&args[0].node);
                if abi::layout_is_i128(l) {
                    let (lo, hi) = self.val_as_i128(v, l);
                    let rlo = self.emit_unop(UnOp::Bswap, FtlcTy::I64, hi);
                    let rhi = self.emit_unop(UnOp::Bswap, FtlcTy::I64, lo);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(rlo, FtlcTy::I64, rhi, FtlcTy::I64));
                    return true;
                }
                let (vi, vt) = self.val_as_scalar(v, l);
                let res = match vt {
                    FtlcTy::I8 => vi,
                    FtlcTy::I16 => {
                        let x32 = self.coerce_int(vi, FtlcTy::I16, FtlcTy::I32, false);
                        let lo = self.emit_binop(BinOp::And, FtlcTy::I32, x32, self.emit_const(FtlcTy::I32, 0xFF));
                        let hi = self.emit_binop(BinOp::Shr, FtlcTy::I32, x32, self.emit_const(FtlcTy::I32, 8));
                        let comb = self.emit_binop(BinOp::Or, FtlcTy::I32, self.emit_binop(BinOp::Shl, FtlcTy::I32, lo, self.emit_const(FtlcTy::I32, 8)), hi);
                        self.coerce_int(comb, FtlcTy::I32, FtlcTy::I16, false)
                    }
                    _ => self.emit_unop(UnOp::Bswap, vt, vi),
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                true
            }
            "bitreverse" => {
                let (v, l) = self.lower_operand(&args[0].node);
                if abi::layout_is_i128(l) {
                    let (lo, hi) = self.val_as_i128(v, l);
                    let rlo = self.emit_bitreverse_u64(hi);
                    let rhi = self.emit_bitreverse_u64(lo);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(rlo, FtlcTy::I64, rhi, FtlcTy::I64));
                    return true;
                }
                let (vi, vt) = self.val_as_scalar(v, l);
                let bytes = ty_byte_size(vt);
                let mut x = self.coerce_int(vi, vt, FtlcTy::I64, false);
                if bytes == 2 {
                    let lo = self.emit_binop(BinOp::And, FtlcTy::I64, x, self.emit_const(FtlcTy::I64, 0x00ff));
                    let hi = self.emit_binop(BinOp::Shr, FtlcTy::I64, x, self.emit_const(FtlcTy::I64, 8));
                    let hi = self.emit_binop(BinOp::And, FtlcTy::I64, hi, self.emit_const(FtlcTy::I64, 0x00ff));
                    let lo_s = self.emit_binop(BinOp::Shl, FtlcTy::I64, lo, self.emit_const(FtlcTy::I64, 8));
                    x = self.emit_binop(BinOp::Or, FtlcTy::I64, lo_s, hi);
                } else if bytes == 4 {
                    let x32 = self.emit_unop(UnOp::Trunc, FtlcTy::I32, x);
                    let sw = self.emit_unop(UnOp::Bswap, FtlcTy::I32, x32);
                    x = self.coerce_int(sw, FtlcTy::I32, FtlcTy::I64, false);
                } else if bytes == 8 {
                    x = self.emit_unop(UnOp::Bswap, FtlcTy::I64, x);
                }
                for (m_hi, m_lo, sh) in [
                    (0xf0f0_f0f0_f0f0_f0f0u64 as i64, 0x0f0f_0f0f_0f0f_0f0fu64 as i64, 4i64),
                    (0xcccc_cccc_cccc_ccccu64 as i64, 0x3333_3333_3333_3333u64 as i64, 2i64),
                    (0xaaaa_aaaa_aaaa_aaaau64 as i64, 0x5555_5555_5555_5555u64 as i64, 1i64),
                ] {
                    let a = self.emit_binop(BinOp::And, FtlcTy::I64, x, self.emit_const(FtlcTy::I64, m_hi));
                    let a = self.emit_binop(BinOp::Shr, FtlcTy::I64, a, self.emit_const(FtlcTy::I64, sh));
                    let b = self.emit_binop(BinOp::And, FtlcTy::I64, x, self.emit_const(FtlcTy::I64, m_lo));
                    let b = self.emit_binop(BinOp::Shl, FtlcTy::I64, b, self.emit_const(FtlcTy::I64, sh));
                    x = self.emit_binop(BinOp::Or, FtlcTy::I64, a, b);
                }
                let res = self.coerce_int(x, FtlcTy::I64, vt, false);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, vt));
                true
            }
            "ctlz" | "ctlz_nonzero" => {
                let (v, l) = self.lower_operand(&args[0].node);
                let dt = abi::layout_scalar_ty(dst.layout).unwrap_or(FtlcTy::I32);
                if abi::layout_is_i128(l) {
                    let (lo, hi) = self.val_as_i128(v, l);
                    let hi_z = self.emit_binop(BinOp::Eq, FtlcTy::I32, hi, self.emit_const(FtlcTy::I64, 0));
                    let clz_hi = self.emit_unop(UnOp::Clz, FtlcTy::I64, hi);
                    let clz_lo = self.emit_binop(BinOp::Add, FtlcTy::I64, self.emit_unop(UnOp::Clz, FtlcTy::I64, lo), self.emit_const(FtlcTy::I64, 64));
                    let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, hi_z, clz_lo, clz_hi) };
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.coerce_int(res, FtlcTy::I64, dt, false), dt));
                    return true;
                }
                let (vi, vt) = self.val_as_scalar(v, l);
                let (res, rt) = if matches!(vt, FtlcTy::I8 | FtlcTy::I16) {
                    let x32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                    let c32 = self.emit_unop(UnOp::Clz, FtlcTy::I32, x32);
                    let sub = if vt == FtlcTy::I8 { 24 } else { 16 };
                    (self.emit_binop(BinOp::Sub, FtlcTy::I32, c32, self.emit_const(FtlcTy::I32, sub)), FtlcTy::I32)
                } else {
                    (self.emit_unop(UnOp::Clz, vt, vi), vt)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.coerce_int(res, rt, dt, false), dt));
                true
            }
            "cttz" | "cttz_nonzero" => {
                let (v, l) = self.lower_operand(&args[0].node);
                let dt = abi::layout_scalar_ty(dst.layout).unwrap_or(FtlcTy::I32);
                if abi::layout_is_i128(l) {
                    let (lo, hi) = self.val_as_i128(v, l);
                    let lo_z = self.emit_binop(BinOp::Eq, FtlcTy::I32, lo, self.emit_const(FtlcTy::I64, 0));
                    let ctz_lo = self.emit_unop(UnOp::Ctz, FtlcTy::I64, lo);
                    let ctz_hi = self.emit_binop(BinOp::Add, FtlcTy::I64, self.emit_unop(UnOp::Ctz, FtlcTy::I64, hi), self.emit_const(FtlcTy::I64, 64));
                    let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, lo_z, ctz_hi, ctz_lo) };
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.coerce_int(res, FtlcTy::I64, dt, false), dt));
                    return true;
                }
                let (vi, vt) = self.val_as_scalar(v, l);
                let (res, rt) = if matches!(vt, FtlcTy::I8 | FtlcTy::I16) {
                    let x32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                    let guard = if vt == FtlcTy::I8 { 0x100 } else { 0x10000 };
                    let x32g = self.emit_binop(BinOp::Or, FtlcTy::I32, x32, self.emit_const(FtlcTy::I32, guard));
                    (self.emit_unop(UnOp::Ctz, FtlcTy::I32, x32g), FtlcTy::I32)
                } else {
                    (self.emit_unop(UnOp::Ctz, vt, vi), vt)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.coerce_int(res, rt, dt, false), dt));
                true
            }
            "ctpop" => {
                let (v, l) = self.lower_operand(&args[0].node);
                let dt = abi::layout_scalar_ty(dst.layout).unwrap_or(FtlcTy::I32);
                if abi::layout_is_i128(l) {
                    let (lo, hi) = self.val_as_i128(v, l);
                    let plo = self.emit_unop(UnOp::Popcnt, FtlcTy::I64, lo);
                    let phi = self.emit_unop(UnOp::Popcnt, FtlcTy::I64, hi);
                    let res = self.emit_binop(BinOp::Add, FtlcTy::I64, plo, phi);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.coerce_int(res, FtlcTy::I64, dt, false), dt));
                    return true;
                }
                let (vi, vt) = self.val_as_scalar(v, l);
                let (res, rt) = if matches!(vt, FtlcTy::I8 | FtlcTy::I16) {
                    let x32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                    (self.emit_unop(UnOp::Popcnt, FtlcTy::I32, x32), FtlcTy::I32)
                } else {
                    (self.emit_unop(UnOp::Popcnt, vt, vi), vt)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(self.coerce_int(res, rt, dt, false), dt));
                true
            }
            "rotate_left" | "rotate_right" => {
                let is_right = name == "rotate_right";
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                if abi::layout_is_i128(al) {
                    let (bi, bt) = self.val_as_scalar(bv, bl);
                    let k64 = self.coerce_int(bi, bt, FtlcTy::I64, false);
                    let k_l = if is_right {
                        self.emit_binop(BinOp::And, FtlcTy::I64, self.emit_binop(BinOp::Sub, FtlcTy::I64, self.emit_const(FtlcTy::I64, 128), k64), self.emit_const(FtlcTy::I64, 127))
                    } else {
                        self.emit_binop(BinOp::And, FtlcTy::I64, k64, self.emit_const(FtlcTy::I64, 127))
                    };
                    let k_r = self.emit_binop(BinOp::And, FtlcTy::I64, self.emit_binop(BinOp::Sub, FtlcTy::I64, self.emit_const(FtlcTy::I64, 128), k_l), self.emit_const(FtlcTy::I64, 127));
                    let u64_l = self.cx.layout_of(self.cx.tcx.types.u64);
                    let shl_v = self.lower_i128_binop(MirBinOp::Shl, av, al, Val::Scalar(k_l, FtlcTy::I64), u64_l, dst.layout);
                    let shr_v = self.lower_i128_binop(MirBinOp::Shr, av, al, Val::Scalar(k_r, FtlcTy::I64), u64_l, dst.layout);
                    let (slo, shi) = self.val_as_i128(shl_v, dst.layout);
                    let (rlo, rhi) = self.val_as_i128(shr_v, dst.layout);
                    let (alo, ahi) = self.val_as_i128(av, al);
                    let is_z = self.emit_binop(BinOp::Eq, FtlcTy::I32, k_l, self.emit_const(FtlcTy::I64, 0));
                    let clo = self.emit_binop(BinOp::Or, FtlcTy::I64, slo, rlo);
                    let chi = self.emit_binop(BinOp::Or, FtlcTy::I64, shi, rhi);
                    let flo = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_z, alo, clo) };
                    let fhi = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is_z, ahi, chi) };
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(flo, FtlcTy::I64, fhi, FtlcTy::I64));
                    return true;
                }
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                if matches!(at, FtlcTy::I8 | FtlcTy::I16) {
                    let bits = (ty_byte_size(at) * 8) as i64;
                    let a32 = self.coerce_int(ai, at, FtlcTy::I32, false);
                    let b32 = self.coerce_int(bi, bt, FtlcTy::I32, false);
                    let sh = self.emit_binop(BinOp::And, FtlcTy::I32, b32, self.emit_const(FtlcTy::I32, bits - 1));
                    let inv = self.emit_binop(BinOp::Sub, FtlcTy::I32, self.emit_const(FtlcTy::I32, bits), sh);
                    let inv = self.emit_binop(BinOp::And, FtlcTy::I32, inv, self.emit_const(FtlcTy::I32, bits - 1));
                    let (l_sh, r_sh) = if is_right { (inv, sh) } else { (sh, inv) };
                    let p1 = self.emit_binop(BinOp::Shl, FtlcTy::I32, a32, l_sh);
                    let p2 = self.emit_binop(BinOp::Shr, FtlcTy::I32, a32, r_sh);
                    let comb = self.emit_binop(BinOp::Or, FtlcTy::I32, p1, p2);
                    let res = self.coerce_int(comb, FtlcTy::I32, at, false);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                    return true;
                }
                let bi_c = self.coerce_int(bi, bt, at, false);
                let sh = if is_right {
                    let bits = self.emit_const(at, (ty_byte_size(at) * 8) as i64);
                    self.emit_binop(BinOp::Sub, at, bits, bi_c)
                } else {
                    bi_c
                };
                let res = self.emit_binop(BinOp::Rotl, at, ai, sh);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
                true
            }
            "wrapping_add" | "unchecked_add" => self.lower_int_intr_binop(BinOp::Add, args, dst),
            "wrapping_sub" | "unchecked_sub" => self.lower_int_intr_binop(BinOp::Sub, args, dst),
            "wrapping_mul" | "unchecked_mul" => self.lower_int_intr_binop(BinOp::Mul, args, dst),
            "copy_nonoverlapping" | "copy" => {
                let (sv, sl) = self.lower_operand(&args[0].node);
                let (dv, dl) = self.lower_operand(&args[1].node);
                let (sp, _) = self.val_as_scalar(sv, sl);
                let (dp, _) = self.val_as_scalar(dv, dl);
                let elem_layout = self.cx.layout_of(substs.type_at(0));
                let elem_sz = elem_layout.size.bytes() as i64;
                if name == "copy_nonoverlapping" {
                    if let Some(cnt) = self.cx.eval_const_int_operand(self.instance, &args[2].node) {
                        if let Some(nb) = (cnt as u64).checked_mul(elem_sz as u64) {
                            if nb == 0 {
                                return true;
                            }
                            if nb <= 64 {
                                self.emit_memcopy(dp, sp, nb as i64, elem_layout.align.bytes().max(1) as u32);
                                return true;
                            }
                        }
                    }
                }
                let (cv, cl) = self.lower_operand(&args[2].node);
                let (ci, ct) = self.val_as_scalar(cv, cl);
                let c64 = self.coerce_int(ci, ct, FtlcTy::I64, false);
                let nb = self.emit_binop(BinOp::Mul, FtlcTy::I64, c64, self.emit_const(FtlcTy::I64, elem_sz));
                let cname = if name == "copy" { "memmove" } else { "memcpy" };
                let f = self.cx.get_or_declare_extern_c(cname, FtlcTy::I64, &[FtlcTy::I64, FtlcTy::I64, FtlcTy::I64]);
                unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, FtlcTy::I64 as u8, [dp, sp, nb].as_ptr(), 3) };
                true
            }
            "write_bytes" => {
                let (dv, dl) = self.lower_operand(&args[0].node);
                let (vv, vl) = self.lower_operand(&args[1].node);
                let (cv, cl) = self.lower_operand(&args[2].node);
                let (dp, _) = self.val_as_scalar(dv, dl);
                let (vi, vt) = self.val_as_scalar(vv, vl);
                let (ci, ct) = self.val_as_scalar(cv, cl);
                let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                let elem_sz = self.cx.layout_of(substs.type_at(0)).size.bytes() as i64;
                let c64 = self.coerce_int(ci, ct, FtlcTy::I64, false);
                let nb = self.emit_binop(BinOp::Mul, FtlcTy::I64, c64, self.emit_const(FtlcTy::I64, elem_sz));
                let f = self.cx.get_or_declare_extern_c("memset", FtlcTy::I64, &[FtlcTy::I64, FtlcTy::I32, FtlcTy::I64]);
                unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, FtlcTy::I64 as u8, [dp, v32, nb].as_ptr(), 3) };
                true
            }
            "volatile_load" => {
                let (pv, pl) = self.lower_operand(&args[0].node);
                let (p, _) = self.val_as_scalar(pv, pl);
                let v = self.load_val_from_ptr(p, dst.layout);
                self.store_val_to_ptr(dst.ptr, dst.layout, v);
                true
            }
            "volatile_store" => {
                let (pv, pl) = self.lower_operand(&args[0].node);
                let (vv, vl) = self.lower_operand(&args[1].node);
                let (p, _) = self.val_as_scalar(pv, pl);
                self.store_val_to_ptr(p, vl, vv);
                true
            }
            _ => false,
        }
    }

    fn emit_bitreverse_u64(&self, val: *mut FtlcInst) -> *mut FtlcInst {
        let mut x = self.emit_unop(UnOp::Bswap, FtlcTy::I64, val);
        for (m_hi, m_lo, sh) in [
            (0xf0f0_f0f0_f0f0_f0f0u64 as i64, 0x0f0f_0f0f_0f0f_0f0fu64 as i64, 4i64),
            (0xcccc_cccc_cccc_ccccu64 as i64, 0x3333_3333_3333_3333u64 as i64, 2i64),
            (0xaaaa_aaaa_aaaa_aaaau64 as i64, 0x5555_5555_5555_5555u64 as i64, 1i64),
        ] {
            let a = self.emit_binop(BinOp::And, FtlcTy::I64, x, self.emit_const(FtlcTy::I64, m_hi));
            let a = self.emit_binop(BinOp::Shr, FtlcTy::I64, a, self.emit_const(FtlcTy::I64, sh));
            let b = self.emit_binop(BinOp::And, FtlcTy::I64, x, self.emit_const(FtlcTy::I64, m_lo));
            let b = self.emit_binop(BinOp::Shl, FtlcTy::I64, b, self.emit_const(FtlcTy::I64, sh));
            x = self.emit_binop(BinOp::Or, FtlcTy::I64, a, b);
        }
        x
    }

    fn lower_int_intr_binop(
        &mut self,
        op: BinOp,
        args: &[Spanned<Operand<'tcx>>],
        dst: PlaceRef<'tcx>,
    ) -> bool {
        let (av, al) = self.lower_operand(&args[0].node);
        let (bv, bl) = self.lower_operand(&args[1].node);
        if abi::layout_is_i128(al) {
            let mir_op = match op {
                BinOp::Add => MirBinOp::Add,
                BinOp::Sub => MirBinOp::Sub,
                BinOp::Mul => MirBinOp::Mul,
                BinOp::SDiv | BinOp::UDiv => MirBinOp::Div,
                BinOp::SRem | BinOp::URem => MirBinOp::Rem,
                BinOp::Or => MirBinOp::BitOr,
                BinOp::Shl => MirBinOp::Shl,
                BinOp::Shr | BinOp::Sar => MirBinOp::Shr,
                _ => return false,
            };
            let res = self.lower_i128_binop(mir_op, av, al, bv, bl, dst.layout);
            self.store_val_to_ptr(dst.ptr, dst.layout, res);
            return true;
        }
        let (ai, at) = self.val_as_scalar(av, al);
        let (bi, bt) = self.val_as_scalar(bv, bl);
        let bi_c = self.coerce_int(bi, bt, at, ty_is_signed(al.ty));
        let res = self.emit_binop(op, at, ai, bi_c);
        self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, at));
        true
    }
}

pub(crate) fn ty_byte_size(t: FtlcTy) -> u32 {
    match t {
        FtlcTy::None => 0,
        FtlcTy::I8 => 1,
        FtlcTy::I16 => 2,
        FtlcTy::I32 | FtlcTy::F32 => 4,
        FtlcTy::I64 | FtlcTy::F64 => 8,
        FtlcTy::V2F64 | FtlcTy::V128 => 16,
        FtlcTy::V256 => 32,
        FtlcTy::V512 => 64,
    }
}

impl<'tcx> HasTyCtxt<'tcx> for CodegenCx<'tcx> {
    fn tcx(&self) -> TyCtxt<'tcx> {
        self.tcx
    }
}

impl<'tcx> HasTypingEnv<'tcx> for CodegenCx<'tcx> {
    fn typing_env(&self) -> TypingEnv<'tcx> {
        TypingEnv::fully_monomorphized()
    }
}

impl<'tcx> rustc_abi::HasDataLayout for CodegenCx<'tcx> {
    fn data_layout(&self) -> &rustc_abi::TargetDataLayout {
        &self.tcx.data_layout
    }
}
