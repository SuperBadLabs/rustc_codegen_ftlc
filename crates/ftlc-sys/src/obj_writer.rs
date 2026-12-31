use crate::*;
use object::{elf, macho};
use object::write::{Object, Relocation, SectionId, StandardSection, Symbol, SymbolId, SymbolSection};
use object::{
    Architecture, BinaryFormat, Endianness, RelocationFlags, SectionFlags, SectionKind,
    SymbolFlags, SymbolKind, SymbolScope,
};
use std::collections::HashMap;
use std::ffi::CStr;

unsafe fn cstr_to_str<'a>(p: *const std::ffi::c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        CStr::from_ptr(p).to_str().unwrap_or("")
    }
}

fn parse_macho_section(spec: &str, default_seg: &str, default_kind: SectionKind) -> (Vec<u8>, Vec<u8>, Option<u32>) {
    let mut parts = spec.split(',').map(str::trim);
    let (seg, sect) = match (parts.next(), parts.next()) {
        (Some(s1), Some(s2)) if !s2.is_empty() => (s1, s2),
        (Some(s1), _) => (default_seg, s1),
        _ => (default_seg, ""),
    };
    let mut parsed_flags: Option<u32> = None;
    for tok in parts {
        let bit = match tok {
            "regular" => Some(0x0u32),
            "zerofill" => Some(macho::S_ZEROFILL),
            "cstring_literals" => Some(macho::S_CSTRING_LITERALS),
            "4byte_literals" => Some(macho::S_4BYTE_LITERALS),
            "8byte_literals" => Some(macho::S_8BYTE_LITERALS),
            "16byte_literals" => Some(macho::S_16BYTE_LITERALS),
            "mod_init_funcs" => Some(macho::S_MOD_INIT_FUNC_POINTERS),
            "mod_term_funcs" => Some(macho::S_MOD_TERM_FUNC_POINTERS),
            "coalesced" => Some(macho::S_COALESCED),
            "interposing" => Some(macho::S_INTERPOSING),
            "pure_instructions" => Some(macho::S_ATTR_PURE_INSTRUCTIONS),
            "some_instructions" => Some(macho::S_ATTR_SOME_INSTRUCTIONS),
            "no_dead_strip" => Some(macho::S_ATTR_NO_DEAD_STRIP),
            "live_support" => Some(macho::S_ATTR_LIVE_SUPPORT),
            "strip_static_syms" => Some(macho::S_ATTR_STRIP_STATIC_SYMS),
            "debug" => Some(macho::S_ATTR_DEBUG),
            "self_modifying_code" => Some(macho::S_ATTR_SELF_MODIFYING_CODE),
            _ => None,
        };
        if let Some(b) = bit {
            let base = parsed_flags.unwrap_or_else(|| match default_kind {
                SectionKind::Text => macho::S_ATTR_PURE_INSTRUCTIONS | macho::S_ATTR_SOME_INSTRUCTIONS,
                SectionKind::UninitializedData => macho::S_ZEROFILL,
                SectionKind::Tls => macho::S_THREAD_LOCAL_REGULAR,
                SectionKind::UninitializedTls => macho::S_THREAD_LOCAL_ZEROFILL,
                _ => 0,
            });
            parsed_flags = Some(base | b);
        }
    }
    let seg_bytes = seg.as_bytes();
    let sect_bytes = sect.as_bytes();
    (
        seg_bytes[..seg_bytes.len().min(16)].to_vec(),
        sect_bytes[..sect_bytes.len().min(16)].to_vec(),
        parsed_flags,
    )
}

fn parse_macosx_deployment_target() -> u32 {
    if let Ok(val) = std::env::var("MACOSX_DEPLOYMENT_TARGET") {
        let mut it = val.trim().split('.');
        if let Some(maj) = it.next().and_then(|s| s.parse::<u32>().ok()) {
            let min = it.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            return (maj << 16) | (min << 8);
        }
    }
    (11 << 16) | (0 << 8)
}

fn mangle_sym(name: &str, is_macho: bool) -> String {
    if !is_macho {
        return name.to_string();
    }
    if let Some(raw) = name.strip_prefix('\x01') {
        raw.to_string()
    } else {
        format!("_{name}")
    }
}

fn parse_data_reloc_flags(format: ObjFormat) -> RelocationFlags {
    match format {
        ObjFormat::ElfX86_64 => RelocationFlags::Elf { r_type: elf::R_X86_64_64 },
        ObjFormat::ElfAArch64 => RelocationFlags::Elf { r_type: elf::R_AARCH64_ABS64 },
        ObjFormat::MachOAArch64 => RelocationFlags::MachO {
            r_type: macho::ARM64_RELOC_UNSIGNED,
            r_pcrel: false,
            r_length: 3,
        },
    }
}

pub fn write_elf_object(res: &FtlcObjResult, debug_meta: Option<&DebugInfoMeta>) -> Result<Vec<u8>, String> {
    write_object(res, ObjFormat::ElfX86_64, debug_meta)
}

pub fn write_object(
    res: &FtlcObjResult,
    format: ObjFormat,
    debug_meta: Option<&DebugInfoMeta>,
) -> Result<Vec<u8>, String> {
    let is_macho = format.is_macho();
    let (bin_fmt, arch) = match format {
        ObjFormat::ElfX86_64 => (BinaryFormat::Elf, Architecture::X86_64),
        ObjFormat::ElfAArch64 => (BinaryFormat::Elf, Architecture::Aarch64),
        ObjFormat::MachOAArch64 => (BinaryFormat::MachO, Architecture::Aarch64),
    };
    let mut obj = Object::new(bin_fmt, arch, Endianness::Little);

    if is_macho {
        obj.set_mangling(object::write::Mangling::None);
        obj.set_subsections_via_symbols();
        let mut bv = object::write::MachOBuildVersion::default();
        bv.platform = macho::PLATFORM_MACOS;
        bv.minos = parse_macosx_deployment_target();
        bv.sdk = 0;
        obj.set_macho_build_version(bv);
    } else {
        // Mark non-executable stack (.note.GNU-stack, empty PROGBITS, flags=0) to silence ld warning
        let _gnu_stack = obj.add_section(vec![], b".note.GNU-stack".to_vec(), SectionKind::Linker);
    }

    let macho_text_sec = if is_macho {
        Some(obj.section_id(StandardSection::Text))
    } else {
        None
    };
    let rodata_sec = obj.section_id(StandardSection::ReadOnlyData);
    let relro_sec = obj.section_id(StandardSection::ReadOnlyDataWithRel);
    let data_sec = obj.section_id(StandardSection::Data);
    let bss_sec = obj.section_id(StandardSection::UninitializedData);
    let mut macho_tdata_sec: Option<SectionId> = None;
    let mut macho_tbss_sec: Option<SectionId> = None;
    let mut macho_tvars_sec: Option<SectionId> = None;
    let (elf_tdata_sec, elf_tbss_sec) = if is_macho {
        (None, None)
    } else {
        (
            Some(obj.section_id(StandardSection::Tls)),
            Some(obj.section_id(StandardSection::UninitializedTls)),
        )
    };

    // 1. Function symbols & sections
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
    let mut custom_secs: HashMap<(Vec<u8>, Vec<u8>), SectionId> = HashMap::new();
    let mut retain_secs: HashMap<SectionId, SectionKind> = HashMap::new();
    let mut func_debug_infos: Vec<dwarf_eh::FuncSectionInfo<'_>> = Vec::with_capacity(funcs.len());

    let mut get_or_add_custom_sec =
        |obj: &mut Object,
         retain: &mut HashMap<SectionId, SectionKind>,
         name: &str,
         kind: SectionKind,
         is_used: bool|
         -> SectionId {
            let (seg, sect, macho_flags) = if is_macho {
                let default_seg = match kind {
                    SectionKind::Text | SectionKind::ReadOnlyData => "__TEXT",
                    _ => "__DATA",
                };
                parse_macho_section(name, default_seg, kind)
            } else {
                (vec![], name.as_bytes().to_vec(), None)
            };
            let key = (seg.clone(), sect.clone());
            let sec = *custom_secs.entry(key).or_insert_with(|| {
                let s = obj.add_section(seg, sect, kind);
                if let Some(fl) = macho_flags {
                    obj.section_mut(s).flags = SectionFlags::MachO { flags: fl };
                } else if is_macho && kind == SectionKind::UninitializedData {
                    obj.section_mut(s).flags = SectionFlags::MachO { flags: macho::S_ZEROFILL };
                }
                s
            });
            if let Some(fl) = macho_flags {
                let cur = match obj.section_mut(sec).flags {
                    SectionFlags::MachO { flags } => flags,
                    _ => 0,
                };
                obj.section_mut(sec).flags = SectionFlags::MachO { flags: cur | fl };
            }
            if is_used {
                retain.insert(sec, kind);
            }
            sec
        };

    // Pass 1: emit canonical function spans
    for (i, f) in funcs.iter().enumerate() {
        let raw_name = unsafe { cstr_to_str(f.name) };
        let sym_name = if raw_name.is_empty() {
            if is_macho { format!("l_fn_{i}") } else { format!(".Lfn_{i}") }
        } else {
            mangle_sym(raw_name, is_macho)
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
        } else if let Some(text_sec) = macho_text_sec {
            // Mach-O hard limit is 255 sections/object: keep normal functions in one __TEXT,__text
            // and rely on MH_SUBSECTIONS_VIA_SYMBOLS for per-symbol -dead_strip!
            if f.is_used != 0 {
                get_or_add_custom_sec(&mut obj, &mut retain_secs, "__TEXT,__used_text", SectionKind::Text, true)
            } else {
                text_sec
            }
        } else {
            let sec_name = format!(".text.{sym_name}");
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
                "function {sym_name} span [{start}..{end}) exceeds code buffer len {}",
                code_slice.len()
            ));
        }
        let align = (f.align as u64).max(16);
        let sec_off = if end > start {
            obj.append_section_data(sec, &code_slice[start..end], align)
        } else {
            let trap: &[u8] = match format {
                ObjFormat::ElfX86_64 => &[0x0F, 0x0B],
                _ => &0xD420_0000u32.to_le_bytes(),
            };
            obj.append_section_data(sec, trap, align)
        };
        let entry_val = sec_off + f.entry_offset as u64;
        let sym_size = if end > start {
            f.size.saturating_sub(f.entry_offset as u64)
        } else {
            match format { ObjFormat::ElfX86_64 => 2, _ => 4 }
        };
        let sym = obj.add_symbol(Symbol {
            name: sym_name.as_bytes().to_vec(),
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
                name: raw_name,
                sym: f,
                sym_id: sym,
                sec,
                sec_off,
            });
        }
        if !raw_name.is_empty() {
            defined_sym_by_name.insert(raw_name.to_string(), sym);
        }
    }

    // Pass 2: emit ICF-folded twins as symbol aliases inside their canonical twin's section
    for (i, f) in funcs.iter().enumerate() {
        if f.fold_target < 0 {
            continue;
        }
        let raw_name = unsafe { cstr_to_str(f.name) };
        let sym_name = if raw_name.is_empty() {
            if is_macho { format!("l_fn_{i}") } else { format!(".Lfn_{i}") }
        } else {
            mangle_sym(raw_name, is_macho)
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
            .ok_or_else(|| format!("folded function {sym_name} targets missing canonical idx {canon}"))?;
        let canon_f = &funcs[canon];
        let scope = if f.exported != 0 {
            SymbolScope::Dynamic
        } else {
            SymbolScope::Compilation
        };
        let sym = obj.add_symbol(Symbol {
            name: sym_name.as_bytes().to_vec(),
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
        if !raw_name.is_empty() {
            defined_sym_by_name.insert(raw_name.to_string(), sym);
        }
    }

    for s in placeholder_syms {
        func_syms.push(s.expect("every func must have a symbol"));
    }
    span_table.sort_unstable_by_key(|&(start, _, _, _)| start);

    // Helper for undefined external symbols (keyed by unmangled name; mangled inside symbol table)
    let mut extern_syms: HashMap<String, SymbolId> = HashMap::new();
    let get_or_add_extern = |obj: &mut Object,
                             defined: &HashMap<String, SymbolId>,
                             ext: &mut HashMap<String, SymbolId>,
                             raw_name: &str,
                             kind: SymbolKind|
     -> SymbolId {
        if let Some(&id) = defined.get(raw_name) {
            return id;
        }
        if let Some(&id) = ext.get(raw_name) {
            return id;
        }
        let mangled = mangle_sym(raw_name, is_macho);
        let id = obj.add_symbol(Symbol {
            name: mangled.into_bytes(),
            value: 0,
            size: 0,
            kind,
            scope: SymbolScope::Unknown,
            weak: false,
            section: SymbolSection::Undefined,
            flags: SymbolFlags::None,
        });
        ext.insert(raw_name.to_string(), id);
        id
    };

    // 3. Emit strings in rodata (__TEXT,__const on Mach-O to safely handle embedded NULs)
    let strings = if res.strings.is_null() || res.n_strings == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.strings, res.n_strings) }
    };
    let mut str_syms: Vec<SymbolId> = Vec::with_capacity(strings.len());
    for (i, s) in strings.iter().enumerate() {
        let bytes = if s.data.is_null() || s.size == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(s.data, s.size as usize) }
        };
        let off = obj.append_section_data(rodata_sec, bytes, 1);
        let sname = if is_macho { format!("l_str_{i}") } else { format!(".Lstr_{i}") };
        let sym = obj.add_symbol(Symbol {
            name: sname.into_bytes(),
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

    // 4. Emit globals
    let globals = if res.globals.is_null() || res.n_globals == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.globals, res.n_globals) }
    };
    let mut glob_syms: Vec<Option<SymbolId>> = vec![None; globals.len()];
    let mut glob_placements: Vec<Option<(SectionId, u64)>> = vec![None; globals.len()];

    for (i, g) in globals.iter().enumerate() {
        if g.is_func_ref != 0 {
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
            mangle_sym(raw_name, is_macho)
        } else if is_macho {
            if raw_name.is_empty() || raw_name == ".LC" {
                format!("l_glob_{i}")
            } else {
                format!("l_glob_{i}_{raw_name}")
            }
        } else if raw_name.is_empty() || raw_name == ".LC" {
            format!(".Lglob_{i}")
        } else {
            format!(".Lglob_{i}_{raw_name}")
        };

        let custom_sec_name = unsafe { cstr_to_str(g.link_section) };
        if is_macho && g.is_tls != 0 {
            // macOS ARM64 Darwin TLV: init data in __thread_data/__thread_bss + 24-byte descriptor in __thread_vars
            let (init_sec, init_off) = if g.is_zero != 0 && g.n_relocs == 0 {
                let tb = *macho_tbss_sec.get_or_insert_with(|| {
                    let s = obj.add_section(b"__DATA".to_vec(), b"__thread_bss".to_vec(), SectionKind::UninitializedTls);
                    obj.section_mut(s).flags = SectionFlags::MachO {
                        flags: macho::S_THREAD_LOCAL_ZEROFILL,
                    };
                    s
                });
                let off = obj.append_section_bss(tb, (g.size as u64).max(1), align);
                (tb, off)
            } else {
                let td = *macho_tdata_sec.get_or_insert_with(|| {
                    let s = obj.add_section(b"__DATA".to_vec(), b"__thread_data".to_vec(), SectionKind::Tls);
                    obj.section_mut(s).flags = SectionFlags::MachO {
                        flags: macho::S_THREAD_LOCAL_REGULAR,
                    };
                    s
                });
                let owned_zeros;
                let bytes: &[u8] = if !g.data.is_null() && g.size > 0 {
                    unsafe { std::slice::from_raw_parts(g.data, g.size as usize) }
                } else {
                    owned_zeros = vec![0u8; (g.size as usize).max(1)];
                    &owned_zeros
                };
                let off = obj.append_section_data(td, bytes, align);
                (td, off)
            };
            let init_sym_name = format!("{sym_name}$tlv$init");
            let init_sym = obj.add_symbol(Symbol {
                name: init_sym_name.into_bytes(),
                value: init_off,
                size: g.size as u64,
                kind: SymbolKind::Tls,
                scope: SymbolScope::Compilation,
                weak: false,
                section: SymbolSection::Section(init_sec),
                flags: SymbolFlags::None,
            });
            let tvars_sec = if g.is_used != 0 {
                let s = get_or_add_custom_sec(&mut obj, &mut retain_secs, "__DATA,__used_tvars", SectionKind::Data, true);
                obj.section_mut(s).flags = SectionFlags::MachO {
                    flags: macho::S_THREAD_LOCAL_VARIABLES | macho::S_ATTR_NO_DEAD_STRIP,
                };
                s
            } else {
                *macho_tvars_sec.get_or_insert_with(|| {
                    let s = obj.add_section(b"__DATA".to_vec(), b"__thread_vars".to_vec(), SectionKind::Data);
                    obj.section_mut(s).flags = SectionFlags::MachO {
                        flags: macho::S_THREAD_LOCAL_VARIABLES,
                    };
                    s
                })
            };
            let desc = [0u8; 24];
            let desc_off = obj.append_section_data(tvars_sec, &desc, 8);
            let bootstrap_sym = get_or_add_extern(&mut obj, &defined_sym_by_name, &mut extern_syms, "_tlv_bootstrap", SymbolKind::Text);
            let u64_reloc = RelocationFlags::MachO {
                r_type: macho::ARM64_RELOC_UNSIGNED,
                r_pcrel: false,
                r_length: 3,
            };
            obj.add_relocation(
                tvars_sec,
                Relocation {
                    offset: desc_off,
                    symbol: bootstrap_sym,
                    addend: 0,
                    flags: u64_reloc,
                },
            )
            .map_err(|e| format!("add TLV bootstrap reloc failed: {e}"))?;
            obj.add_relocation(
                tvars_sec,
                Relocation {
                    offset: desc_off + 16,
                    symbol: init_sym,
                    addend: 0,
                    flags: u64_reloc,
                },
            )
            .map_err(|e| format!("add TLV init reloc failed: {e}"))?;
            let desc_sym = obj.add_symbol(Symbol {
                name: sym_name.into_bytes(),
                value: desc_off,
                size: 24,
                kind: SymbolKind::Tls,
                scope,
                weak: false,
                section: SymbolSection::Section(tvars_sec),
                flags: SymbolFlags::None,
            });
            glob_syms[i] = Some(desc_sym);
            // Any relocs inside the TLS initializer attach to init_sec at init_off
            glob_placements[i] = Some((init_sec, init_off));
            if g.exported != 0 && !raw_name.is_empty() {
                defined_sym_by_name.insert(raw_name.to_string(), desc_sym);
            }
            continue;
        }

        let (sec, off) = if g.is_tls != 0 {
            if g.is_zero != 0 && g.n_relocs == 0 {
                let s = if !custom_sec_name.is_empty() {
                    get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, SectionKind::UninitializedTls, g.is_used != 0)
                } else if g.is_used != 0 {
                    get_or_add_custom_sec(&mut obj, &mut retain_secs, &format!(".tbss.used.{sym_name}"), SectionKind::UninitializedTls, true)
                } else {
                    elf_tbss_sec.expect("ELF .tbss must exist")
                };
                let off = obj.append_section_bss(s, (g.size as u64).max(1), align);
                (s, off)
            } else {
                let s = if !custom_sec_name.is_empty() {
                    get_or_add_custom_sec(&mut obj, &mut retain_secs, custom_sec_name, SectionKind::Tls, g.is_used != 0)
                } else if g.is_used != 0 {
                    get_or_add_custom_sec(&mut obj, &mut retain_secs, &format!(".tdata.used.{sym_name}"), SectionKind::Tls, true)
                } else {
                    elf_tdata_sec.expect("ELF .tdata must exist")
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
            } else if g.is_used != 0 {
                let sname = if is_macho {
                    "__DATA,__used_bss".to_string()
                } else {
                    format!(".bss.used.{sym_name}")
                };
                get_or_add_custom_sec(&mut obj, &mut retain_secs, &sname, SectionKind::UninitializedData, true)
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
                let sname = if is_macho {
                    match kind {
                        SectionKind::ReadOnlyData => "__TEXT,__used_const".to_string(),
                        _ => "__DATA,__used_data".to_string(),
                    }
                } else {
                    format!(".data.used.{sym_name}")
                };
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
            name: sym_name.into_bytes(),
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
        if g.exported != 0 && !raw_name.is_empty() {
            defined_sym_by_name.insert(raw_name.to_string(), sym);
        }
    }

    // 5. Emit global-to-global / global-to-func / global-to-string data relocations
    let data_reloc_flags = parse_data_reloc_flags(format);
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
            let rel_off = base_off + gr.offset as u64;
            let rel_addend = if is_macho {
                // On Mach-O ARM64_RELOC_UNSIGNED, statics.rs passes gr.addend which already matches
                // the inline bytes written to g.data — overwrite directly instead of doubling!
                let sec_data = obj.section_mut(sec).data_mut();
                let at = rel_off as usize;
                if at + 8 <= sec_data.len() {
                    sec_data[at..at + 8].copy_from_slice(&gr.addend.to_le_bytes());
                }
                0
            } else {
                gr.addend
            };
            obj.add_relocation(
                sec,
                Relocation {
                    offset: rel_off,
                    symbol: target_sym,
                    addend: rel_addend,
                    flags: data_reloc_flags,
                },
            )
            .map_err(|e| format!("add global reloc failed: {e}"))?;
        }
    }

    // 6. Emit .text / __TEXT,__text relocations
    let relocs = if res.relocs.is_null() || res.n_relocs == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.relocs, res.n_relocs) }
    };
    let mut macho_text_relocs: HashMap<SectionId, Vec<Relocation>> = HashMap::new();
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
        let rel_offset = fn_sec_off + (cr_off - span_start);
        let (flags, addend) = match format {
            ObjFormat::ElfX86_64 => {
                let (rt, add) = match cr.kind {
                    RELOC_CALL_REL32 => (elf::R_X86_64_PLT32, cr.addend - 4),
                    RELOC_PC32 => (elf::R_X86_64_PC32, cr.addend - 4),
                    RELOC_GOTPCREL => (elf::R_X86_64_GOTPCREL, cr.addend - 4),
                    RELOC_ABS64 => (elf::R_X86_64_64, cr.addend),
                    RELOC_GOTTPOFF => (elf::R_X86_64_GOTTPOFF, cr.addend - 4),
                    k => return Err(format!("unknown x86_64 code reloc kind {k}")),
                };
                (RelocationFlags::Elf { r_type: rt }, add)
            }
            ObjFormat::ElfAArch64 => {
                let word = if (cr_off as usize) + 4 <= code_slice.len() {
                    u32::from_le_bytes(code_slice[cr_off as usize..cr_off as usize + 4].try_into().unwrap())
                } else {
                    0
                };
                let rt = match cr.kind {
                    RELOC_A64_CALL26 => {
                        if (word & 0xFC00_0000) == 0x1400_0000 {
                            elf::R_AARCH64_JUMP26
                        } else {
                            elf::R_AARCH64_CALL26
                        }
                    }
                    RELOC_A64_ADR_PAGE21 => elf::R_AARCH64_ADR_PREL_PG_HI21,
                    RELOC_A64_ADD_LO12 => {
                        if (word & 0x3B00_0000) == 0x3900_0000 {
                            let scale = if (word & 0x0480_0000) == 0x0480_0000 && (word >> 30) == 0 {
                                4
                            } else {
                                word >> 30
                            };
                            match scale {
                                0 => elf::R_AARCH64_LDST8_ABS_LO12_NC,
                                1 => elf::R_AARCH64_LDST16_ABS_LO12_NC,
                                2 => elf::R_AARCH64_LDST32_ABS_LO12_NC,
                                3 => elf::R_AARCH64_LDST64_ABS_LO12_NC,
                                4 => elf::R_AARCH64_LDST128_ABS_LO12_NC,
                                _ => elf::R_AARCH64_ADD_ABS_LO12_NC,
                            }
                        } else {
                            elf::R_AARCH64_ADD_ABS_LO12_NC
                        }
                    }
                    RELOC_A64_GOT_PAGE21 => elf::R_AARCH64_ADR_GOT_PAGE,
                    RELOC_A64_GOT_LO12 => elf::R_AARCH64_LD64_GOT_LO12_NC,
                    RELOC_A64_TLSDESC_PAGE21 => elf::R_AARCH64_TLSDESC_ADR_PAGE21,
                    RELOC_A64_TLSDESC_LO12 => elf::R_AARCH64_TLSDESC_LD64_LO12,
                    RELOC_A64_TLSDESC_ADD => elf::R_AARCH64_TLSDESC_ADD_LO12,
                    RELOC_A64_TLSDESC_CALL => elf::R_AARCH64_TLSDESC_CALL,
                    k => return Err(format!("unknown aarch64 ELF code reloc kind {k}")),
                };
                (RelocationFlags::Elf { r_type: rt }, cr.addend)
            }
            ObjFormat::MachOAArch64 => {
                if cr.addend != 0 {
                    match cr.kind {
                        RELOC_A64_GOT_PAGE21
                        | RELOC_A64_GOT_LO12
                        | RELOC_A64_TLVP_PAGE21
                        | RELOC_A64_TLVP_LO12 => {
                            return Err(format!(
                                "Mach-O GOT/TLVP relocation does not support non-zero addend {}",
                                cr.addend
                            ));
                        }
                        _ => {
                            if !(-(1i64 << 23)..(1i64 << 23)).contains(&cr.addend) {
                                return Err(format!(
                                    "Mach-O ARM64_RELOC_ADDEND out of signed 24-bit range: {}",
                                    cr.addend
                                ));
                            }
                        }
                    }
                }
                let (rt, pcrel, len) = match cr.kind {
                    RELOC_A64_CALL26 => (macho::ARM64_RELOC_BRANCH26, true, 2),
                    RELOC_A64_ADR_PAGE21 => (macho::ARM64_RELOC_PAGE21, true, 2),
                    RELOC_A64_ADD_LO12 => (macho::ARM64_RELOC_PAGEOFF12, false, 2),
                    RELOC_A64_GOT_PAGE21 => (macho::ARM64_RELOC_GOT_LOAD_PAGE21, true, 2),
                    RELOC_A64_GOT_LO12 => (macho::ARM64_RELOC_GOT_LOAD_PAGEOFF12, false, 2),
                    RELOC_A64_TLVP_PAGE21 => (macho::ARM64_RELOC_TLVP_LOAD_PAGE21, true, 2),
                    RELOC_A64_TLVP_LO12 => (macho::ARM64_RELOC_TLVP_LOAD_PAGEOFF12, false, 2),
                    k => return Err(format!("unknown aarch64 Mach-O code reloc kind {k}")),
                };
                (
                    RelocationFlags::MachO {
                        r_type: rt,
                        r_pcrel: pcrel,
                        r_length: len,
                    },
                    cr.addend,
                )
            }
        };
        let rel = Relocation {
            offset: rel_offset,
            symbol: target_sym,
            addend,
            flags,
        };
        if is_macho {
            macho_text_relocs.entry(fn_sec).or_default().push(rel);
        } else {
            obj.add_relocation(fn_sec, rel)
                .map_err(|e| format!("add text reloc failed: {e}"))?;
        }
    }
    if is_macho {
        for (sec_id, mut list) in macho_text_relocs {
            // Sort descending by offset so object::write::macho's need_reverse() stays false
            list.sort_by(|a, b| b.offset.cmp(&a.offset));
            for rel in list {
                obj.add_relocation(sec_id, rel)
                    .map_err(|e| format!("add text reloc failed: {e}"))?;
            }
        }
    }

    // 7. Emit DWARF v4 debug sections
    if let Some(meta) = debug_meta {
        dwarf_eh::emit_dwarf_sections(&mut obj, format, res, &func_debug_infos, meta)?;
    }

    // 8. Emit .eh_frame / __TEXT,__eh_frame + LSDA
    dwarf_eh::emit_eh_sections(&mut obj, format, res, &func_debug_infos, &mut |obj, pers_name| {
        get_or_add_extern(obj, &defined_sym_by_name, &mut extern_syms, pers_name, SymbolKind::Text)
    })?;

    // Apply retain / no-dead-strip flags on any section holding #[used] items
    for (sec_id, kind) in retain_secs {
        let sec = obj.section_mut(sec_id);
        if is_macho {
            let cur = match sec.flags {
                SectionFlags::MachO { flags } => flags,
                _ => match kind {
                    SectionKind::Text => macho::S_ATTR_PURE_INSTRUCTIONS | macho::S_ATTR_SOME_INSTRUCTIONS,
                    SectionKind::UninitializedData => macho::S_ZEROFILL,
                    SectionKind::Tls => macho::S_THREAD_LOCAL_REGULAR,
                    SectionKind::UninitializedTls => macho::S_THREAD_LOCAL_ZEROFILL,
                    _ => 0,
                },
            };
            sec.flags = SectionFlags::MachO {
                flags: cur | macho::S_ATTR_NO_DEAD_STRIP,
            };
        } else {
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
    }

    obj.write().map_err(|e| format!("object write failed: {e}"))
}
