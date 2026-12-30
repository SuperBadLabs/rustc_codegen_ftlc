use crate::*;
use object::elf;
use object::write::{Object, Relocation, SectionId, StandardSection, Symbol, SymbolId, SymbolSection};
use object::{Architecture, BinaryFormat, Endianness, RelocationFlags, SectionFlags, SectionKind, SymbolFlags, SymbolKind, SymbolScope};
use std::collections::HashMap;
use std::ffi::CStr;

unsafe fn cstr_to_str<'a>(p: *const std::ffi::c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        CStr::from_ptr(p).to_str().unwrap_or("")
    }
}

pub fn write_elf_object(res: &FtlcObjResult, debug_meta: Option<&DebugInfoMeta>) -> Result<Vec<u8>, String> {
    let mut obj = Object::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
    // Mark non-executable stack (.note.GNU-stack, empty PROGBITS, flags=0) to silence ld warning
    let _gnu_stack = obj.add_section(vec![], b".note.GNU-stack".to_vec(), object::SectionKind::Linker);

    let rodata_sec = obj.section_id(StandardSection::ReadOnlyData);
    let relro_sec = obj.section_id(StandardSection::ReadOnlyDataWithRel);
    let data_sec = obj.section_id(StandardSection::Data);
    let bss_sec = obj.section_id(StandardSection::UninitializedData);
    let tdata_sec = obj.section_id(StandardSection::Tls);
    let tbss_sec = obj.section_id(StandardSection::UninitializedTls);

    // 1. Function symbols & per-function ELF sections (.text.<sym>) for --gc-sections
    let code_slice = if res.code.is_null() || res.code_size == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.code, res.code_size) }
    };
    let funcs = if res.funcs.is_null() || res.n_funcs == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.funcs, res.n_funcs) }
    };
    let mut func_syms: Vec<SymbolId> = Vec::with_capacity(funcs.len());
    let mut func_sec: Vec<Option<(SectionId, u64)>> = vec![None; funcs.len()];
    let mut span_table: Vec<(u64, u64, SectionId, u64)> = Vec::with_capacity(funcs.len());
    let mut defined_sym_by_name: HashMap<String, SymbolId> = HashMap::new();
    let mut placeholder_syms: Vec<Option<SymbolId>> = vec![None; funcs.len()];
    let mut custom_secs: HashMap<(String, SectionKind), SectionId> = HashMap::new();
    let mut retain_secs: HashMap<SectionId, SectionKind> = HashMap::new();
    let mut func_debug_infos: Vec<dwarf_eh::FuncSectionInfo<'_>> = Vec::with_capacity(funcs.len());

    let mut get_or_add_custom_sec =
        |obj: &mut Object, retain: &mut HashMap<SectionId, SectionKind>, name: &str, kind: SectionKind, is_used: bool| -> SectionId {
        let key = (name.to_string(), kind);
        let sec = *custom_secs.entry(key).or_insert_with(|| {
            obj.add_section(vec![], name.as_bytes().to_vec(), kind)
        });
        if is_used {
            retain.insert(sec, kind);
        }
        sec
    };

    // Pass 1: emit one .text.<name> (or custom #[link_section]) section per canonical function span
    for (i, f) in funcs.iter().enumerate() {
        let raw_name = unsafe { cstr_to_str(f.name) };
        let name = if raw_name.is_empty() {
            format!(".Lfn_{i}")
        } else {
            raw_name.to_string()
        };
        if f.fold_target >= 0 {
            continue;
        }
        let scope = if f.exported != 0 {
            SymbolScope::Dynamic
        } else {
            SymbolScope::Compilation
        };
        let custom_sec_name = unsafe { cstr_to_str(f.link_section) };
        let sec = if !custom_sec_name.is_empty() {
            get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, SectionKind::Text, f.is_used != 0)
        } else {
            let sec_name = format!(".text.{name}");
            let s = obj.add_section(vec![], sec_name.into_bytes(), SectionKind::Text);
            if f.is_used != 0 {
                retain_secs.insert(s, SectionKind::Text);
            }
            s
        };
        let start = f.span_offset as usize;
        let end = start.saturating_add(f.size as usize);
        if end > code_slice.len() {
            return Err(format!(
                "function {name} span [{start}..{end}) exceeds code buffer len {}",
                code_slice.len()
            ));
        }
        let align = (f.align as u64).max(16);
        let sec_off = if end > start {
            obj.append_section_data(sec, &code_slice[start..end], align)
        } else {
            0
        };
        let entry_val = sec_off + f.entry_offset as u64;
        let sym_size = f.size.saturating_sub(f.entry_offset as u64);
        let sym = obj.add_symbol(Symbol {
            name: name.as_bytes().to_vec(),
            value: entry_val,
            size: sym_size,
            kind: SymbolKind::Text,
            scope,
            weak: f.exported == 2,
            section: SymbolSection::Section(sec),
            flags: SymbolFlags::None,
        });
        placeholder_syms[i] = Some(sym);
        func_sec[i] = Some((sec, entry_val));
        if end > start {
            span_table.push((f.span_offset, f.span_offset + f.size, sec, sec_off));
            func_debug_infos.push(dwarf_eh::FuncSectionInfo {
                name: unsafe { cstr_to_str(f.name) },
                sym: f,
                sec,
                sec_off,
            });
        }
        defined_sym_by_name.insert(name, sym);
    }

    // Pass 2: emit ICF-folded twins as symbol aliases inside their canonical twin's section
    for (i, f) in funcs.iter().enumerate() {
        if f.fold_target < 0 {
            continue;
        }
        let raw_name = unsafe { cstr_to_str(f.name) };
        let name = if raw_name.is_empty() {
            format!(".Lfn_{i}")
        } else {
            raw_name.to_string()
        };
        let mut canon = f.fold_target as usize;
        let mut hops = 0usize;
        while canon < funcs.len() && funcs[canon].fold_target >= 0 && hops < funcs.len() {
            canon = funcs[canon].fold_target as usize;
            hops += 1;
        }
        let (canon_sec, canon_val) = func_sec
            .get(canon)
            .and_then(|x| *x)
            .ok_or_else(|| format!("folded function {name} targets missing canonical idx {canon}"))?;
        let canon_f = &funcs[canon];
        let scope = if f.exported != 0 {
            SymbolScope::Dynamic
        } else {
            SymbolScope::Compilation
        };
        let sym = obj.add_symbol(Symbol {
            name: name.as_bytes().to_vec(),
            value: canon_val,
            size: canon_f.size.saturating_sub(canon_f.entry_offset as u64),
            kind: SymbolKind::Text,
            scope,
            weak: f.exported == 2,
            section: SymbolSection::Section(canon_sec),
            flags: SymbolFlags::None,
        });
        placeholder_syms[i] = Some(sym);
        func_sec[i] = Some((canon_sec, canon_val));
        defined_sym_by_name.insert(name, sym);
    }

    for s in placeholder_syms {
        func_syms.push(s.expect("every func must have a symbol"));
    }
    span_table.sort_unstable_by_key(|&(start, _, _, _)| start);

    // Helper for undefined external symbols (deduplicated by name)
    let mut extern_syms: HashMap<String, SymbolId> = HashMap::new();
    let get_or_add_extern = |obj: &mut Object,
                             defined: &HashMap<String, SymbolId>,
                             ext: &mut HashMap<String, SymbolId>,
                             name: &str,
                             kind: SymbolKind|
     -> SymbolId {
        if let Some(&id) = defined.get(name) {
            return id;
        }
        if let Some(&id) = ext.get(name) {
            return id;
        }
        let id = obj.add_symbol(Symbol {
            name: name.as_bytes().to_vec(),
            value: 0,
            size: 0,
            kind,
            scope: SymbolScope::Unknown,
            weak: false,
            section: SymbolSection::Undefined,
            flags: SymbolFlags::None,
        });
        ext.insert(name.to_string(), id);
        id
    };

    // 3. Emit strings in .rodata
    let strings = if res.strings.is_null() || res.n_strings == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.strings, res.n_strings) }
    };
    let mut str_syms: Vec<SymbolId> = Vec::with_capacity(strings.len());
    for (i, s) in strings.iter().enumerate() {
        let bytes = unsafe { std::slice::from_raw_parts(s.data, s.size as usize) };
        let off = obj.append_section_data(rodata_sec, bytes, 1);
        let sym = obj.add_symbol(Symbol {
            name: format!(".Lstr_{i}").into_bytes(),
            value: off,
            size: bytes.len() as u64,
            kind: SymbolKind::Data,
            scope: SymbolScope::Compilation,
            weak: false,
            section: SymbolSection::Section(rodata_sec),
            flags: SymbolFlags::None,
        });
        str_syms.push(sym);
    }

    // 4. Emit globals (.rodata / .data.rel.ro / .data / .bss / Undefined)
    let globals = if res.globals.is_null() || res.n_globals == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.globals, res.n_globals) }
    };
    let mut glob_syms: Vec<Option<SymbolId>> = vec![None; globals.len()];
    let mut glob_placements: Vec<Option<(SectionId, u64)>> = vec![None; globals.len()];

    for (i, g) in globals.iter().enumerate() {
        if g.is_func_ref != 0 {
            // Pseudo-global pointing to a function (resolved directly in code relocs)
            continue;
        }
        let raw_name = unsafe { cstr_to_str(g.name) };
        let align = (g.align as u64).max(1);
        if g.is_extern != 0 {
            let kind = if g.is_tls != 0 { SymbolKind::Tls } else { SymbolKind::Data };
            let sym = get_or_add_extern(&mut obj, &defined_sym_by_name, &mut extern_syms, raw_name, kind);
            glob_syms[i] = Some(sym);
            continue;
        }

        let scope = if g.exported != 0 {
            SymbolScope::Dynamic
        } else {
            SymbolScope::Compilation
        };
        let sym_name = if g.exported != 0 && !raw_name.is_empty() {
            raw_name.to_string()
        } else if raw_name.is_empty() || raw_name == ".LC" {
            format!(".Lglob_{i}")
        } else {
            format!(".Lglob_{i}_{raw_name}")
        };

        let custom_sec_name = unsafe { cstr_to_str(g.link_section) };
        let (sec, off) = if g.is_tls != 0 {
            if g.is_zero != 0 && g.n_relocs == 0 {
                let s = if !custom_sec_name.is_empty() {
                    get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, SectionKind::UninitializedTls, g.is_used != 0)
                } else {
                    tbss_sec
                };
                let off = obj.append_section_bss(s, (g.size as u64).max(1), align);
                (s, off)
            } else {
                let s = if !custom_sec_name.is_empty() {
                    get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, SectionKind::Tls, g.is_used != 0)
                } else {
                    tdata_sec
                };
                let owned_zeros;
                let bytes: &[u8] = if !g.data.is_null() && g.size > 0 {
                    unsafe { std::slice::from_raw_parts(g.data, g.size as usize) }
                } else {
                    owned_zeros = vec![0u8; (g.size as usize).max(1)];
                    &owned_zeros
                };
                let off = obj.append_section_data(s, bytes, align);
                (s, off)
            }
        } else if g.is_zero != 0 && g.n_relocs == 0 {
            let s = if !custom_sec_name.is_empty() {
                get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, SectionKind::UninitializedData, g.is_used != 0)
            } else {
                bss_sec
            };
            let off = obj.append_section_bss(s, (g.size as u64).max(1), align);
            (s, off)
        } else {
            let sec = if !custom_sec_name.is_empty() {
                let kind = if g.is_ro != 0 {
                    if g.n_relocs > 0 { SectionKind::ReadOnlyDataWithRel } else { SectionKind::ReadOnlyData }
                } else {
                    SectionKind::Data
                };
                get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, kind, g.is_used != 0)
            } else if g.is_used != 0 {
                let kind = if g.is_ro != 0 {
                    if g.n_relocs > 0 { SectionKind::ReadOnlyDataWithRel } else { SectionKind::ReadOnlyData }
                } else {
                    SectionKind::Data
                };
                let sname = format!(".data.used.{sym_name}");
                get_or_add_custom_sec(&mut obj, &mut retain_secs, &sname, kind, true)
            } else if g.is_ro != 0 {
                if g.n_relocs > 0 { relro_sec } else { rodata_sec }
            } else {
                data_sec
            };
            let owned_zeros;
            let bytes: &[u8] = if !g.data.is_null() && g.size > 0 {
                unsafe { std::slice::from_raw_parts(g.data, g.size as usize) }
            } else {
                owned_zeros = vec![0u8; (g.size as usize).max(1)];
                &owned_zeros
            };
            let off = obj.append_section_data(sec, bytes, align);
            (sec, off)
        };

        let sym = obj.add_symbol(Symbol {
            name: sym_name.as_bytes().to_vec(),
            value: off,
            size: g.size as u64,
            kind: if g.is_tls != 0 { SymbolKind::Tls } else { SymbolKind::Data },
            scope,
            weak: false,
            section: SymbolSection::Section(sec),
            flags: SymbolFlags::None,
        });
        glob_syms[i] = Some(sym);
        glob_placements[i] = Some((sec, off));
        if g.exported != 0 {
            defined_sym_by_name.insert(sym_name, sym);
        }
    }

    // 5. Emit global-to-global / global-to-func / global-to-string data relocations
    for (i, g) in globals.iter().enumerate() {
        if g.n_relocs == 0 || g.relocs.is_null() {
            continue;
        }
        let (sec, base_off) = glob_placements[i]
            .ok_or_else(|| format!("global {i} has relocs but no section placement"))?;
        let grelocs = unsafe { std::slice::from_raw_parts(g.relocs, g.n_relocs as usize) };
        for gr in grelocs {
            let target_sym = match gr.target_kind {
                TARGET_FUNC => func_syms[gr.target_index as usize],
                TARGET_EXTERN_FUNC => {
                    let name = unsafe { cstr_to_str(gr.target_name) };
                    get_or_add_extern(&mut obj, &defined_sym_by_name, &mut extern_syms, name, SymbolKind::Text)
                }
                TARGET_GLOBAL => glob_syms[gr.target_index as usize]
                    .ok_or_else(|| format!("global reloc targets missing global {}", gr.target_index))?,
                TARGET_STRING => str_syms[gr.target_index as usize],
                k => return Err(format!("unknown global reloc target_kind {k}")),
            };
            obj.add_relocation(
                sec,
                Relocation {
                    offset: base_off + gr.offset as u64,
                    symbol: target_sym,
                    addend: gr.addend,
                    flags: RelocationFlags::Elf { r_type: elf::R_X86_64_64 },
                },
            )
            .map_err(|e| format!("add global reloc failed: {e}"))?;
        }
    }

    // 6. Emit .text relocations
    let relocs = if res.relocs.is_null() || res.n_relocs == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.relocs, res.n_relocs) }
    };
    for cr in relocs {
        let target_sym = match cr.target_kind {
            TARGET_FUNC => func_syms[cr.target_index as usize],
            TARGET_EXTERN_FUNC => {
                let name = unsafe { cstr_to_str(cr.target_name) };
                get_or_add_extern(&mut obj, &defined_sym_by_name, &mut extern_syms, name, SymbolKind::Text)
            }
            TARGET_GLOBAL => glob_syms[cr.target_index as usize]
                .ok_or_else(|| format!("code reloc targets missing global {}", cr.target_index))?,
            TARGET_STRING => str_syms[cr.target_index as usize],
            k => return Err(format!("unknown code reloc target_kind {k}")),
        };
        let (r_type, addend) = match cr.kind {
            RELOC_CALL_REL32 => (elf::R_X86_64_PLT32, cr.addend - 4),
            RELOC_PC32 => (elf::R_X86_64_PC32, cr.addend - 4),
            RELOC_GOTPCREL => (elf::R_X86_64_GOTPCREL, cr.addend - 4),
            RELOC_ABS64 => (elf::R_X86_64_64, cr.addend),
            RELOC_GOTTPOFF => (elf::R_X86_64_GOTTPOFF, cr.addend - 4),
            k => return Err(format!("unknown code reloc kind {k}")),
        };
        let cr_off = cr.offset as u64;
        let idx = span_table.partition_point(|&(start, _, _, _)| start <= cr_off);
        let (span_start, span_end, fn_sec, fn_sec_off) = if idx > 0 {
            span_table[idx - 1]
        } else {
            return Err(format!("code reloc at offset {cr_off} precedes all function spans"));
        };
        if cr_off < span_start || cr_off >= span_end {
            return Err(format!(
                "code reloc at offset {cr_off} falls outside nearest function span [{span_start}..{span_end})"
            ));
        }
        obj.add_relocation(
            fn_sec,
            Relocation {
                offset: fn_sec_off + (cr_off - span_start),
                symbol: target_sym,
                addend,
                flags: RelocationFlags::Elf { r_type },
            },
        )
        .map_err(|e| format!("add text reloc failed: {e}"))?;
    }

    // 7. Emit DWARF v4 debug sections (.debug_line, .debug_ranges, .debug_abbrev, .debug_info)
    if let Some(meta) = debug_meta {
        dwarf_eh::emit_dwarf_sections(&mut obj, res, &func_debug_infos, meta)?;
    }

    // 8. Emit .eh_frame (CFI) + .gcc_except_table.<fn> (Itanium LSDA)
    dwarf_eh::emit_eh_sections(&mut obj, res, &func_debug_infos, &mut |obj, pers_name| {
        get_or_add_extern(obj, &defined_sym_by_name, &mut extern_syms, pers_name, SymbolKind::Text)
    })?;

    // Apply SHF_GNU_RETAIN on any section holding #[used] items so --gc-sections preserves them
    for (sec_id, kind) in retain_secs {
        let sec = obj.section_mut(sec_id);
        let base_flags = match kind {
            SectionKind::Text => elf::SHF_ALLOC | elf::SHF_EXECINSTR,
            SectionKind::ReadOnlyData => elf::SHF_ALLOC,
            SectionKind::ReadOnlyDataWithRel => elf::SHF_ALLOC | elf::SHF_WRITE,
            SectionKind::Tls | SectionKind::UninitializedTls => elf::SHF_ALLOC | elf::SHF_WRITE | elf::SHF_TLS,
            _ => elf::SHF_ALLOC | elf::SHF_WRITE,
        };
        sec.flags = SectionFlags::Elf {
            sh_flags: u64::from(base_flags | elf::SHF_GNU_RETAIN),
        };
    }

    obj.write().map_err(|e| format!("ELF object write failed: {e}"))
}
