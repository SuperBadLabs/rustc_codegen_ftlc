use crate::mir_lower::CodegenCx;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::interpret::{AllocId, Allocation, GlobalAlloc};
use rustc_middle::ty::{self, Instance};

impl<'tcx> CodegenCx<'tcx> {
    pub fn define_static(&mut self, def_id: DefId, exported: bool) -> i32 {
        if let Some(&idx) = self.static_globals.get(&def_id) {
            return idx;
        }
        let instance = Instance::mono(self.tcx, def_id);
        let raw_sym = self.tcx.symbol_name(instance).name;
        let sym = raw_sym.strip_prefix('\x01').unwrap_or(raw_sym).to_string();
        let is_tls = self.tcx.is_thread_local_static(def_id)
            || self.tcx.codegen_fn_attrs(def_id).flags.contains(
                rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::THREAD_LOCAL,
            );
        if self.tcx.is_foreign_item(def_id) {
            let idx = if is_tls {
                self.ftlc.add_tls_global(&sym, None, 8, 8, true, false, true)
            } else {
                self.ftlc.add_global(&sym, None, 8, 8, false, true, false, true)
            };
            self.static_globals.insert(def_id, idx);
            return idx;
        }
        let alloc = self.tcx.eval_static_initializer(def_id).expect("eval_static_initializer failed");
        let is_ro = !self.tcx.is_mutable_static(def_id)
            && matches!(alloc.inner().mutability, rustc_ast::Mutability::Not);
        let cfa = self.tcx.codegen_fn_attrs(def_id);
        let link_section = cfa.link_section.map(|s| s.as_str().to_string());
        let is_used = cfa.flags.intersects(
            rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::USED_COMPILER
                | rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::USED_LINKER,
        );
        let exported = exported || is_used;
        let idx = if is_tls {
            let a = alloc.inner();
            let raw = a.inspect_with_uninit_and_ptr_outside_interpreter(0..a.len());
            let all_zero = raw.iter().all(|&b| b == 0);
            self.ftlc.add_tls_global(
                &sym,
                if all_zero { None } else { Some(raw) },
                (a.len() as u32).max(1),
                (a.align.bytes() as u32).max(1),
                all_zero,
                exported,
                false,
            )
        } else {
            self.define_allocation(Some(&sym), alloc.inner(), is_ro, exported, Some(def_id))
        };
        if link_section.is_some() || is_used {
            self.ftlc.global_set_link_section(idx, link_section.as_deref(), is_used);
        }
        self.static_globals.insert(def_id, idx);
        idx
    }

    pub fn declare_or_get_static(&mut self, def_id: DefId, force_tls: bool) -> i32 {
        if let Some(&idx) = self.static_globals.get(&def_id) {
            return idx;
        }
        if let Some(&exported) = self.local_statics.get(&def_id) {
            return self.define_static(def_id, exported);
        }
        // Not defined in this CGU (either owned by another CGU or an external crate): emit extern ref.
        let instance = Instance::mono(self.tcx, def_id);
        let raw_sym = self.tcx.symbol_name(instance).name;
        let sym = raw_sym.strip_prefix('\x01').unwrap_or(raw_sym).to_string();
        let is_tls = force_tls
            || self.tcx.is_thread_local_static(def_id)
            || self.tcx.codegen_fn_attrs(def_id).flags.contains(
                rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::THREAD_LOCAL,
            );
        let idx = if is_tls {
            self.ftlc.add_tls_global(&sym, None, 8, 8, true, false, true)
        } else {
            self.ftlc.add_global(&sym, None, 8, 8, false, true, false, true)
        };
        self.static_globals.insert(def_id, idx);
        idx
    }

    pub fn get_or_define_alloc_id(&mut self, alloc_id: AllocId) -> i32 {
        if let Some(&idx) = self.alloc_globals.get(&alloc_id) {
            return idx;
        }
        match self.tcx.global_alloc(alloc_id) {
            GlobalAlloc::Memory(const_alloc) => {
                let idx = self.define_allocation(None, const_alloc.inner(), true, false, None);
                self.alloc_globals.insert(alloc_id, idx);
                idx
            }
            GlobalAlloc::Static(def_id) => {
                let idx = self.declare_or_get_static(def_id, false);
                self.alloc_globals.insert(alloc_id, idx);
                idx
            }
            GlobalAlloc::Function { instance } => {
                let f = self.get_or_declare_fn(instance);
                let idx = self.ftlc.add_func_addr_global(f);
                self.alloc_globals.insert(alloc_id, idx);
                idx
            }
            GlobalAlloc::VTable(ty, dyn_ty) => {
                let principal = dyn_ty.principal().map(|p| self.tcx.instantiate_bound_regions_with_erased(p));
                let vtable_alloc = self.tcx.vtable_allocation((ty, principal));
                let idx = self.get_or_define_alloc_id(vtable_alloc);
                self.alloc_globals.insert(alloc_id, idx);
                idx
            }
            GlobalAlloc::TypeId { .. } => {
                let idx = self.ftlc.add_global("", None, 1, 1, true, true, false, false);
                self.alloc_globals.insert(alloc_id, idx);
                idx
            }
        }
    }

    pub fn define_allocation(
        &mut self,
        name: Option<&str>,
        alloc: &Allocation,
        is_ro: bool,
        exported: bool,
        owner_static: Option<DefId>,
    ) -> i32 {
        let size = alloc.len() as u32;
        let align = alloc.align.bytes() as u32;
        let raw_bytes = alloc.inspect_with_uninit_and_ptr_outside_interpreter(0..alloc.len());
        let has_relocs = !alloc.provenance().ptrs().is_empty();
        let all_zero = !has_relocs && raw_bytes.iter().all(|&b| b == 0);

        let sym_name = name.unwrap_or("");
        let g_idx = self.ftlc.add_global(
            sym_name,
            if all_zero { None } else { Some(raw_bytes) },
            size.max(1),
            align.max(1),
            is_ro,
            all_zero,
            exported,
            false,
        );
        if let Some(did) = owner_static {
            self.static_globals.insert(did, g_idx);
        }

        for &(offset, prov) in alloc.provenance().ptrs().iter() {
            let off_u32 = offset.bytes() as u32;
            let addend = if (off_u32 as usize + 8) <= raw_bytes.len() {
                i64::from_le_bytes(raw_bytes[off_u32 as usize..off_u32 as usize + 8].try_into().unwrap())
            } else {
                0
            };
            let target_alloc = prov.alloc_id();
            match self.tcx.global_alloc(target_alloc) {
                GlobalAlloc::TypeId { .. } => {
                    // TypeId provenance is CTFE-only; raw_bytes already contains the TypeId hash.
                }
                GlobalAlloc::Function { instance } => {
                    let f = self.get_or_declare_fn(instance);
                    self.ftlc.global_add_reloc_func(g_idx, off_u32, f, addend);
                }
                _ => {
                    let target_g = self.get_or_define_alloc_id(target_alloc);
                    self.ftlc.global_add_reloc_global(g_idx, off_u32, target_g, addend);
                }
            }
        }
        g_idx
    }

    pub fn get_vtable_global(&mut self, ty: ty::Ty<'tcx>, trait_ref: Option<ty::ExistentialTraitRef<'tcx>>) -> i32 {
        let vtable_alloc = self.tcx.vtable_allocation((ty, trait_ref));
        self.get_or_define_alloc_id(vtable_alloc)
    }
}
