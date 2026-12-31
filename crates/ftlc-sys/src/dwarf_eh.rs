use crate::{FtlcCfiRow, FtlcCfiSave, FtlcEhSite, FtlcFuncSym, FtlcLineEntry, FtlcObjResult, ObjFormat};
use object::{elf, macho};
use object::write::{Object, Relocation, SectionId, Symbol, SymbolId, SymbolSection};
use object::{RelocationFlags, SectionFlags, SectionKind, SymbolFlags, SymbolKind, SymbolScope};

/// Caller-supplied DWARF v4 source-location & compile-unit metadata.
/// Only populated when `-C debuginfo` != `None`.
#[derive(Clone, Debug, Default)]
pub struct DebugInfoMeta {
    pub producer: String,
    pub comp_dir: String,
    pub cu_name: String,
    /// 1-based DWARF include directories (`dir_idx` in `files`).
    pub dirs: Vec<String>,
    /// 1-based DWARF file table: `(dir_idx, filename)`.
    pub files: Vec<(u32, String)>,
    /// 1-based location table indexed by `FtlcLineEntry::loc_id` / `FtlcFuncSym::decl_loc`.
    /// Tuple is `(file_idx, line, col)`.
    pub locs: Vec<(u32, u32, u16)>,
}

/// Information about a non-folded defined function needed by DWARF & EH emitters.
pub struct FuncSectionInfo<'a> {
    pub name: &'a str,
    pub sym: &'a FtlcFuncSym,
    pub sym_id: SymbolId,
    pub sec: SectionId,
    pub sec_off: u64,
}

#[inline]
fn write_uleb128(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let mut byte = (val & 0x7f) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

#[inline]
fn write_sleb128(out: &mut Vec<u8>, mut val: i64) {
    loop {
        let byte = (val as u8) & 0x7f;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

#[inline]
fn uleb128_len(mut val: u64) -> usize {
    let mut n = 1;
    while val >= 0x80 {
        val >>= 7;
        n += 1;
    }
    n
}

#[inline]
fn write_cstr(out: &mut Vec<u8>, s: &str) {
    for &b in s.as_bytes() {
        if b != 0 {
            out.push(b);
        }
    }
    out.push(0);
}

#[inline]
fn patch_u32(out: &mut [u8], at: usize, val: u32) {
    out[at..at + 4].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn patch_u64(out: &mut [u8], at: usize, val: u64) {
    out[at..at + 8].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn pad_align_8(out: &mut Vec<u8>, start: usize) {
    while (out.len() - start) % 8 != 0 {
        out.push(0); // DW_CFA_nop
    }
}

fn abs64_flags(format: ObjFormat) -> RelocationFlags {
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

fn abs32_flags(format: ObjFormat) -> RelocationFlags {
    match format {
        ObjFormat::ElfX86_64 => RelocationFlags::Elf { r_type: elf::R_X86_64_32 },
        ObjFormat::ElfAArch64 => RelocationFlags::Elf { r_type: elf::R_AARCH64_ABS32 },
        ObjFormat::MachOAArch64 => RelocationFlags::MachO {
            r_type: macho::ARM64_RELOC_UNSIGNED,
            r_pcrel: false,
            r_length: 2,
        },
    }
}

/// Emit DWARF v4 debug_line, debug_ranges, debug_abbrev, and debug_info.
pub fn emit_dwarf_sections(
    obj: &mut Object,
    format: ObjFormat,
    res: &FtlcObjResult,
    func_infos: &[FuncSectionInfo<'_>],
    meta: &DebugInfoMeta,
) -> Result<(), String> {
    let is_macho = format.is_macho();
    let line_entries: &[FtlcLineEntry] = if res.line_entries.is_null() || res.n_line_entries == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.line_entries, res.n_line_entries) }
    };

    let (seg, line_name, ranges_name, abbrev_name, info_name) = if is_macho {
        (
            b"__DWARF".to_vec(),
            b"__debug_line".to_vec(),
            b"__debug_ranges".to_vec(),
            b"__debug_abbrev".to_vec(),
            b"__debug_info".to_vec(),
        )
    } else {
        (
            vec![],
            b".debug_line".to_vec(),
            b".debug_ranges".to_vec(),
            b".debug_abbrev".to_vec(),
            b".debug_info".to_vec(),
        )
    };
    let debug_line_sec = obj.add_section(seg.clone(), line_name, SectionKind::Debug);
    let debug_ranges_sec = obj.add_section(seg.clone(), ranges_name, SectionKind::Debug);
    let debug_abbrev_sec = obj.add_section(seg.clone(), abbrev_name, SectionKind::Debug);
    let debug_info_sec = obj.add_section(seg, info_name, SectionKind::Debug);

    let line_sym = obj.section_symbol(debug_line_sec);
    let ranges_sym = obj.section_symbol(debug_ranges_sec);
    let abbrev_sym = obj.section_symbol(debug_abbrev_sec);

    // ------------------------------------------------------------------
    // 1. debug_line (DWARF v4)
    // ------------------------------------------------------------------
    let mut line_data: Vec<u8> = Vec::with_capacity(256 + line_entries.len() * 6);
    let mut line_relocs: Vec<(u64, SymbolId, i64)> = Vec::new();

    line_data.extend_from_slice(&0u32.to_le_bytes()); // unit_length placeholder
    line_data.extend_from_slice(&4u16.to_le_bytes()); // version = 4
    line_data.extend_from_slice(&0u32.to_le_bytes()); // header_length placeholder
    let hdr_start = line_data.len();
    line_data.push(if format.is_aarch64() { 4 } else { 1 }); // minimum_instruction_length
    line_data.push(1); // maximum_operations_per_instruction
    line_data.push(1); // default_is_stmt
    line_data.push((-5i8) as u8); // line_base
    line_data.push(14); // line_range
    line_data.push(13); // opcode_base
    line_data.extend_from_slice(&[0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1]);

    for dir in &meta.dirs {
        write_cstr(&mut line_data, dir);
    }
    line_data.push(0);

    if meta.files.is_empty() {
        write_cstr(&mut line_data, &meta.cu_name);
        write_uleb128(&mut line_data, 0);
        write_uleb128(&mut line_data, 0);
        write_uleb128(&mut line_data, 0);
    } else {
        for (dir_idx, fname) in &meta.files {
            write_cstr(&mut line_data, fname);
            write_uleb128(&mut line_data, u64::from(*dir_idx));
            write_uleb128(&mut line_data, 0);
            write_uleb128(&mut line_data, 0);
        }
    }
    line_data.push(0);

    let hdr_len = (line_data.len() - hdr_start) as u32;
    patch_u32(&mut line_data, 6, hdr_len);

    let min_inst_len = if format.is_aarch64() { 4u32 } else { 1u32 };

    for fi in func_infos {
        let f = fi.sym;
        if f.size == 0 || f.n_lines == 0 {
            continue;
        }
        let ls = f.lines_start as usize;
        let le = ls.saturating_add(f.n_lines as usize).min(line_entries.len());
        let entries = &line_entries[ls..le];
        if entries.is_empty() {
            continue;
        }
        let fn_target_sym = if is_macho {
            fi.sym_id
        } else {
            obj.section_symbol(fi.sec)
        };
        let fn_target_addend = if is_macho {
            0i64
        } else {
            fi.sec_off as i64
        };
        let mut opened = false;
        let mut cur_file: u32 = 1;
        let mut cur_line: u32 = 1;
        let mut cur_col: u16 = 0;
        let mut cur_pc: u32 = 0;
        let fn_size_u32 = f.size as u32;

        for ent in entries {
            if ent.offset >= fn_size_u32 || ent.loc_id == 0 {
                continue;
            }
            let Some(&(file_idx, line, col)) = meta.locs.get((ent.loc_id - 1) as usize) else {
                continue;
            };
            if file_idx == 0 || line == 0 {
                continue;
            }
            if !opened {
                line_data.push(0);
                write_uleb128(&mut line_data, 9);
                line_data.push(2);
                let addr_off = line_data.len() as u64;
                line_data.extend_from_slice(&0u64.to_le_bytes());
                line_relocs.push((addr_off, fn_target_sym, fn_target_addend));
                opened = true;
                cur_pc = 0;
            }
            if file_idx != cur_file {
                line_data.push(4);
                write_uleb128(&mut line_data, u64::from(file_idx));
                cur_file = file_idx;
            }
            if line != cur_line {
                line_data.push(3);
                write_sleb128(&mut line_data, i64::from(line) - i64::from(cur_line));
                cur_line = line;
            }
            if col != cur_col {
                line_data.push(5);
                write_uleb128(&mut line_data, u64::from(col));
                cur_col = col;
            }
            if ent.offset > cur_pc {
                line_data.push(2);
                write_uleb128(&mut line_data, u64::from((ent.offset - cur_pc) / min_inst_len));
                cur_pc = ent.offset;
            }
            line_data.push(1);
        }
        if opened {
            if fn_size_u32 > cur_pc {
                line_data.push(2);
                write_uleb128(&mut line_data, u64::from((fn_size_u32 - cur_pc) / min_inst_len));
            }
            line_data.push(0);
            write_uleb128(&mut line_data, 1);
            line_data.push(1);
        }
    }

    let line_unit_len = (line_data.len() - 4) as u32;
    patch_u32(&mut line_data, 0, line_unit_len);
    let line_base = obj.append_section_data(debug_line_sec, &line_data, 1);
    let r64 = abs64_flags(format);
    let r32 = abs32_flags(format);
    for (off, sym, addend) in line_relocs {
        obj.add_relocation(
            debug_line_sec,
            Relocation {
                offset: line_base + off,
                symbol: sym,
                addend,
                flags: r64,
            },
        )
        .map_err(|e| format!("add debug_line reloc failed: {e}"))?;
    }

    // ------------------------------------------------------------------
    // 2. debug_ranges
    // ------------------------------------------------------------------
    let mut ranges_data: Vec<u8> = Vec::with_capacity((func_infos.len() + 1) * 16);
    let mut ranges_relocs: Vec<(u64, SymbolId, i64)> = Vec::with_capacity(func_infos.len() * 2);
    for fi in func_infos {
        if fi.sym.size == 0 {
            continue;
        }
        if is_macho {
            let fn_len = fi.sym.size.saturating_sub(fi.sym.entry_offset as u64);
            let lo_off = ranges_data.len() as u64;
            ranges_data.extend_from_slice(&0u64.to_le_bytes());
            ranges_relocs.push((lo_off, fi.sym_id, 0));
            let hi_off = ranges_data.len() as u64;
            ranges_data.extend_from_slice(&fn_len.to_le_bytes());
            ranges_relocs.push((hi_off, fi.sym_id, 0));
        } else {
            let fn_sec_sym = obj.section_symbol(fi.sec);
            let lo_off = ranges_data.len() as u64;
            ranges_data.extend_from_slice(&0u64.to_le_bytes());
            ranges_relocs.push((lo_off, fn_sec_sym, (fi.sec_off + fi.sym.entry_offset as u64) as i64));
            let hi_off = ranges_data.len() as u64;
            ranges_data.extend_from_slice(&0u64.to_le_bytes());
            ranges_relocs.push((hi_off, fn_sec_sym, (fi.sec_off + fi.sym.size) as i64));
        }
    }
    ranges_data.extend_from_slice(&0u64.to_le_bytes());
    ranges_data.extend_from_slice(&0u64.to_le_bytes());
    let ranges_base = obj.append_section_data(debug_ranges_sec, &ranges_data, 1);
    for (off, sym, addend) in ranges_relocs {
        obj.add_relocation(
            debug_ranges_sec,
            Relocation {
                offset: ranges_base + off,
                symbol: sym,
                addend,
                flags: r64,
            },
        )
        .map_err(|e| format!("add debug_ranges reloc failed: {e}"))?;
    }

    // ------------------------------------------------------------------
    // 3. debug_abbrev
    // ------------------------------------------------------------------
    let mut abbrev: Vec<u8> = Vec::new();
    write_uleb128(&mut abbrev, 1);
    write_uleb128(&mut abbrev, 0x11);
    abbrev.push(1);
    for &(attr, form) in &[
        (0x25u64, 0x08u64), // DW_AT_producer, DW_FORM_string
        (0x13, 0x05),       // DW_AT_language, DW_FORM_data2
        (0x03, 0x08),       // DW_AT_name, DW_FORM_string
        (0x1b, 0x08),       // DW_AT_comp_dir, DW_FORM_string
        (0x11, 0x01),       // DW_AT_low_pc, DW_FORM_addr
        (0x10, 0x17),       // DW_AT_stmt_list, DW_FORM_sec_offset
        (0x55, 0x17),       // DW_AT_ranges, DW_FORM_sec_offset
    ] {
        write_uleb128(&mut abbrev, attr);
        write_uleb128(&mut abbrev, form);
    }
    abbrev.push(0);
    abbrev.push(0);

    write_uleb128(&mut abbrev, 2);
    write_uleb128(&mut abbrev, 0x2e);
    abbrev.push(0);
    for &(attr, form) in &[
        (0x03u64, 0x08u64), // DW_AT_name, DW_FORM_string
        (0x6e, 0x08),       // DW_AT_linkage_name, DW_FORM_string
        (0x11, 0x01),       // DW_AT_low_pc, DW_FORM_addr
        (0x12, 0x07),       // DW_AT_high_pc, DW_FORM_data8
        (0x3a, 0x0f),       // DW_AT_decl_file, DW_FORM_udata
        (0x3b, 0x0f),       // DW_AT_decl_line, DW_FORM_udata
    ] {
        write_uleb128(&mut abbrev, attr);
        write_uleb128(&mut abbrev, form);
    }
    abbrev.push(0);
    abbrev.push(0);
    abbrev.push(0);
    obj.append_section_data(debug_abbrev_sec, &abbrev, 1);

    // ------------------------------------------------------------------
    // 4. debug_info
    // ------------------------------------------------------------------
    let mut info: Vec<u8> = Vec::with_capacity(128 + func_infos.len() * 64);
    let mut info_relocs32: Vec<(u64, SymbolId, i64)> = Vec::new();
    let mut info_relocs64: Vec<(u64, SymbolId, i64)> = Vec::new();

    info.extend_from_slice(&0u32.to_le_bytes());
    info.extend_from_slice(&4u16.to_le_bytes());
    let abbrev_rel_off = info.len() as u64;
    info.extend_from_slice(&0u32.to_le_bytes());
    if !is_macho {
        info_relocs32.push((abbrev_rel_off, abbrev_sym, 0));
    }
    info.push(8);

    write_uleb128(&mut info, 1);
    write_cstr(&mut info, &meta.producer);
    info.extend_from_slice(&0x001cu16.to_le_bytes());
    write_cstr(&mut info, &meta.cu_name);
    write_cstr(&mut info, &meta.comp_dir);
    info.extend_from_slice(&0u64.to_le_bytes());
    let stmt_rel_off = info.len() as u64;
    info.extend_from_slice(&0u32.to_le_bytes());
    if !is_macho {
        info_relocs32.push((stmt_rel_off, line_sym, 0));
    }
    let rng_rel_off = info.len() as u64;
    info.extend_from_slice(&0u32.to_le_bytes());
    if !is_macho {
        info_relocs32.push((rng_rel_off, ranges_sym, 0));
    }

    for fi in func_infos {
        let f = fi.sym;
        if f.size <= f.entry_offset as u64 {
            continue;
        }
        let (decl_file, decl_line) = if f.decl_loc > 0 {
            meta.locs
                .get((f.decl_loc - 1) as usize)
                .map(|&(fi_id, ln, _)| (fi_id, ln))
                .unwrap_or((1, 1))
        } else {
            (1, 1)
        };
        write_uleb128(&mut info, 2);
        write_cstr(&mut info, fi.name);
        write_cstr(&mut info, fi.name);
        let pc_off = info.len() as u64;
        info.extend_from_slice(&0u64.to_le_bytes());
        if is_macho {
            info_relocs64.push((pc_off, fi.sym_id, 0));
        } else {
            let fn_sec_sym = obj.section_symbol(fi.sec);
            info_relocs64.push((pc_off, fn_sec_sym, (fi.sec_off + f.entry_offset as u64) as i64));
        }
        info.extend_from_slice(&(f.size - f.entry_offset as u64).to_le_bytes());
        write_uleb128(&mut info, u64::from(decl_file));
        write_uleb128(&mut info, u64::from(decl_line));
    }
    info.push(0);

    let info_unit_len = (info.len() - 4) as u32;
    patch_u32(&mut info, 0, info_unit_len);
    let info_base = obj.append_section_data(debug_info_sec, &info, 1);
    for (off, sym, addend) in info_relocs32 {
        obj.add_relocation(
            debug_info_sec,
            Relocation {
                offset: info_base + off,
                symbol: sym,
                addend,
                flags: r32,
            },
        )
        .map_err(|e| format!("add debug_info reloc32 failed: {e}"))?;
    }
    for (off, sym, addend) in info_relocs64 {
        obj.add_relocation(
            debug_info_sec,
            Relocation {
                offset: info_base + off,
                symbol: sym,
                addend,
                flags: r64,
            },
        )
        .map_err(|e| format!("add debug_info reloc64 failed: {e}"))?;
    }

    Ok(())
}

/// Emit `.eh_frame` / `__TEXT,__eh_frame` and Itanium LSDA tables.
pub fn emit_eh_sections(
    obj: &mut Object,
    format: ObjFormat,
    res: &FtlcObjResult,
    func_infos: &[FuncSectionInfo<'_>],
    get_personality_sym: &mut impl FnMut(&mut Object, &str) -> SymbolId,
) -> Result<(), String> {
    let is_macho = format.is_macho();
    let is_a64 = format.is_aarch64();
    let code_align: u64 = if is_a64 { 4 } else { 1 };
    let ra_reg: u64 = if is_a64 { 30 } else { 16 };
    let init_cfa_reg: u8 = if is_a64 { 31 } else { 7 }; // SP vs RSP
    let init_cfa_off: i32 = if is_a64 { 0 } else { 8 };

    let cfi_rows: &[FtlcCfiRow] = if res.cfi_rows.is_null() || res.n_cfi_rows == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.cfi_rows, res.n_cfi_rows) }
    };
    let cfi_saves: &[FtlcCfiSave] = if res.cfi_saves.is_null() || res.n_cfi_saves == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.cfi_saves, res.n_cfi_saves) }
    };
    let eh_sites: &[FtlcEhSite] = if res.eh_sites.is_null() || res.n_eh_sites == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.eh_sites, res.n_eh_sites) }
    };

    let any_cfi = func_infos.iter().any(|fi| fi.sym.has_cfi != 0 && fi.sym.size > fi.sym.entry_offset as u64);
    let any_eh = func_infos.iter().any(|fi| fi.sym.n_eh > 0 && fi.sym.size > fi.sym.entry_offset as u64);
    if !any_cfi && !any_eh {
        return Ok(());
    }

    let eh_sec = if is_macho {
        let s = obj.add_section(
            b"__TEXT".to_vec(),
            b"__eh_frame".to_vec(),
            SectionKind::ReadOnlyData,
        );
        // Verified from rustc --emit=obj on Apple Silicon macOS
        obj.section_mut(s).flags = SectionFlags::MachO {
            flags: 0x6800_000b,
        };
        s
    } else {
        let sec_kind = if is_a64 {
            SectionKind::ReadOnlyData
        } else {
            SectionKind::Elf(elf::SHT_X86_64_UNWIND)
        };
        let s = obj.add_section(vec![], b".eh_frame".to_vec(), sec_kind);
        obj.section_mut(s).flags = SectionFlags::Elf {
            sh_flags: u64::from(elf::SHF_ALLOC),
        };
        s
    };

    let macho_lsda_sec = if is_macho && any_eh {
        Some(obj.add_section(
            b"__TEXT".to_vec(),
            b"__gcc_except_tab".to_vec(),
            SectionKind::ReadOnlyData,
        ))
    } else {
        None
    };

    let mut eh: Vec<u8> = Vec::with_capacity(64 + func_infos.len() * 64);
    let mut eh_elf_relocs: Vec<(u64, SymbolId, i64)> = Vec::new();
    let mut macho_pers_reloc: Option<(u64, SymbolId)> = None;
    let mut macho_sub_relocs: Vec<(u64, SymbolId, SymbolId)> = Vec::new(); // (field_off, target_sym, field_sym)
    let mut fde_field_syms: Vec<(u64, SymbolId)> = Vec::new(); // (field_off, field_local_sym)

    let emit_init_cfa = |buf: &mut Vec<u8>| {
        buf.push(0x0c); // DW_CFA_def_cfa
        write_uleb128(buf, u64::from(init_cfa_reg));
        write_uleb128(buf, init_cfa_off as u64);
        if !is_a64 {
            buf.push(0x80 | 16); // DW_CFA_offset rip, 1
            write_uleb128(buf, 1);
        }
    };

    // FDE/LSDA pointer encoding:
    // - ELF: pcrel | sdata4 (0x1b)
    // - Mach-O ARM64: pcrel | absptr (0x10) with paired SUBTRACTOR + UNSIGNED relocs (verified from rustc!)
    let fde_enc: u8 = if is_macho { 0x10 } else { 0x1b };

    // CIE 0 ("zR")
    let cie0_start = eh.len();
    eh.extend_from_slice(&0u32.to_le_bytes());
    eh.extend_from_slice(&0u32.to_le_bytes());
    eh.push(1);
    write_cstr(&mut eh, "zR");
    write_uleb128(&mut eh, code_align);
    write_sleb128(&mut eh, -8);
    write_uleb128(&mut eh, ra_reg);
    write_uleb128(&mut eh, 1);
    eh.push(fde_enc);
    emit_init_cfa(&mut eh);
    pad_align_8(&mut eh, cie0_start);
    let cie0_len = (eh.len() - cie0_start - 4) as u32;
    patch_u32(&mut eh, cie0_start, cie0_len);

    // CIE 1 ("zPLR")
    let mut cie1_start: Option<usize> = None;
    let mut pers_sym_opt: Option<SymbolId> = None;
    if any_eh {
        let pers_name = if !res.personality_sym.is_null() {
            unsafe { std::ffi::CStr::from_ptr(res.personality_sym).to_str().unwrap_or("rust_eh_personality") }
        } else {
            "rust_eh_personality"
        };
        let pers_sym = get_personality_sym(obj, pers_name);
        pers_sym_opt = Some(pers_sym);

        let c1 = eh.len();
        eh.extend_from_slice(&0u32.to_le_bytes());
        eh.extend_from_slice(&0u32.to_le_bytes());
        eh.push(1);
        write_cstr(&mut eh, "zPLR");
        write_uleb128(&mut eh, code_align);
        write_sleb128(&mut eh, -8);
        write_uleb128(&mut eh, ra_reg);
        write_uleb128(&mut eh, 7); // 1 (penc) + 4 (pers) + 1 (lenc) + 1 (fenc)
        eh.push(0x9b); // DW_EH_PE_pcrel | DW_EH_PE_indirect | DW_EH_PE_sdata4
        let pers_rel_off = eh.len() as u64;
        eh.extend_from_slice(&0u32.to_le_bytes());
        if is_macho {
            macho_pers_reloc = Some((pers_rel_off, pers_sym));
        } else {
            let ref_sec = obj.section_id(object::write::StandardSection::ReadOnlyDataWithRel);
            let ref_off = obj.append_section_data(ref_sec, &[0u8; 8], 8);
            let ref_sym = obj.add_symbol(Symbol {
                name: format!(".L_DW.ref.{pers_name}").into_bytes(),
                value: ref_off,
                size: 8,
                kind: SymbolKind::Data,
                scope: SymbolScope::Compilation,
                weak: false,
                section: SymbolSection::Section(ref_sec),
                flags: SymbolFlags::None,
            });
            obj.add_relocation(
                ref_sec,
                Relocation {
                    offset: ref_off,
                    symbol: pers_sym,
                    addend: 0,
                    flags: abs64_flags(format),
                },
            )
            .map_err(|e| format!("add DW.ref personality reloc failed: {e}"))?;
            eh_elf_relocs.push((pers_rel_off, ref_sym, 0));
        }
        eh.push(fde_enc); // LSDA enc
        eh.push(fde_enc); // FDE enc
        emit_init_cfa(&mut eh);
        pad_align_8(&mut eh, c1);
        let c1_len = (eh.len() - c1 - 4) as u32;
        patch_u32(&mut eh, c1, c1_len);
        cie1_start = Some(c1);
    }

    // Track Mach-O compact unwind records if emitting __eh_frame for ld64 DWARF fallback
    let mut cu_entries: Vec<(SymbolId, u32, Option<SymbolId>, Option<SymbolId>, u32)> = Vec::new();
    let mut fde_idx = 0u32;

    for fi in func_infos {
        let f = fi.sym;
        if (f.has_cfi == 0 && f.n_eh == 0) || f.size <= f.entry_offset as u64 {
            continue;
        }
        let entry_off = f.entry_offset;
        let fn_size_u32 = f.size as u32;
        let fn_len = fn_size_u32 - entry_off;

        let lsda_sym = if f.n_eh > 0 {
            let es = f.eh_start as usize;
            let ee = es.saturating_add(f.n_eh as usize).min(eh_sites.len());
            let mut sites: Vec<FtlcEhSite> = eh_sites[es..ee]
                .iter()
                .copied()
                .filter(|s| s.call_end > s.call_start && s.call_start >= entry_off && s.call_end <= fn_size_u32)
                .collect();
            sites.sort_by_key(|s| s.call_start);
            if sites.is_empty() {
                None
            } else {
                let lsda_bytes = build_lsda(&sites, entry_off, fn_size_u32);
                if let Some(lsda_sec) = macho_lsda_sec {
                    let loff = obj.append_section_data(lsda_sec, &lsda_bytes, 4);
                    let lsym = obj.add_symbol(Symbol {
                        name: format!("l_GCC_except_{fde_idx}").into_bytes(),
                        value: loff,
                        size: lsda_bytes.len() as u64,
                        kind: SymbolKind::Data,
                        scope: SymbolScope::Compilation,
                        weak: false,
                        section: SymbolSection::Section(lsda_sec),
                        flags: SymbolFlags::None,
                    });
                    Some(lsym)
                } else {
                    let lsda_sec_name = format!(".gcc_except_table.{}", fi.name);
                    let lsda_sec = obj.add_section(vec![], lsda_sec_name.into_bytes(), SectionKind::ReadOnlyData);
                    obj.append_section_data(lsda_sec, &lsda_bytes, 4);
                    Some(obj.section_symbol(lsda_sec))
                }
            }
        } else {
            None
        };

        let target_cie = if lsda_sym.is_some() {
            cie1_start.unwrap_or(cie0_start)
        } else {
            cie0_start
        };

        let fde_start = eh.len();
        eh.extend_from_slice(&0u32.to_le_bytes());
        let cie_ptr_off = eh.len();
        let cie_ptr = (cie_ptr_off - target_cie) as u32;
        eh.extend_from_slice(&cie_ptr.to_le_bytes());

        let pc_begin_off = eh.len() as u64;
        if is_macho {
            eh.extend_from_slice(&0u64.to_le_bytes());
            eh.extend_from_slice(&u64::from(fn_len).to_le_bytes());
            let fsym = obj.add_symbol(Symbol {
                name: format!("l_eh_pc_{fde_idx}").into_bytes(),
                value: pc_begin_off, // patched with eh_base below
                size: 0,
                kind: SymbolKind::Data,
                scope: SymbolScope::Compilation,
                weak: false,
                section: SymbolSection::Section(eh_sec),
                flags: SymbolFlags::None,
            });
            fde_field_syms.push((pc_begin_off, fsym));
            macho_sub_relocs.push((pc_begin_off, fi.sym_id, fsym));
        } else {
            let fn_sec_sym = obj.section_symbol(fi.sec);
            eh.extend_from_slice(&0u32.to_le_bytes());
            eh_elf_relocs.push((pc_begin_off, fn_sec_sym, (fi.sec_off + entry_off as u64) as i64));
            eh.extend_from_slice(&fn_len.to_le_bytes());
        }

        if let Some(lsym) = lsda_sym {
            if is_macho {
                write_uleb128(&mut eh, 8);
                let lsda_rel_off = eh.len() as u64;
                eh.extend_from_slice(&0u64.to_le_bytes());
                let lfsym = obj.add_symbol(Symbol {
                    name: format!("l_eh_lsda_{fde_idx}").into_bytes(),
                    value: lsda_rel_off,
                    size: 0,
                    kind: SymbolKind::Data,
                    scope: SymbolScope::Compilation,
                    weak: false,
                    section: SymbolSection::Section(eh_sec),
                    flags: SymbolFlags::None,
                });
                fde_field_syms.push((lsda_rel_off, lfsym));
                macho_sub_relocs.push((lsda_rel_off, lsym, lfsym));
            } else {
                write_uleb128(&mut eh, 4);
                let lsda_rel_off = eh.len() as u64;
                eh.extend_from_slice(&0u32.to_le_bytes());
                eh_elf_relocs.push((lsda_rel_off, lsym, 0));
            }
        } else {
            write_uleb128(&mut eh, 0);
        }

        // CFI row program
        let cs = f.cfi_start as usize;
        let ce = cs.saturating_add(f.n_cfi as usize).min(cfi_rows.len());
        let ss = f.saves_start as usize;
        let se = ss.saturating_add(f.n_saves as usize).min(cfi_saves.len());
        let rows = &cfi_rows[cs..ce];
        let saves = &cfi_saves[ss..se];

        let mut cur_at = entry_off;
        let mut cur_off = init_cfa_off;
        let mut cur_reg = init_cfa_reg;
        let mut cur_saved = 0u8;

        for r in rows {
            if r.at < entry_off || r.at >= fn_size_u32 {
                continue;
            }
            if r.at > cur_at {
                let delta = (r.at - cur_at) / (code_align as u32);
                if delta > 0 {
                    if delta < 64 {
                        eh.push(0x40 | (delta as u8));
                    } else if delta < 256 {
                        eh.push(0x02);
                        eh.push(delta as u8);
                    } else if delta < 65536 {
                        eh.push(0x03);
                        eh.extend_from_slice(&(delta as u16).to_le_bytes());
                    } else {
                        eh.push(0x04);
                        eh.extend_from_slice(&delta.to_le_bytes());
                    }
                }
                cur_at = r.at;
            }
            if r.cfa_reg != cur_reg {
                eh.push(0x0c); // DW_CFA_def_cfa
                write_uleb128(&mut eh, u64::from(r.cfa_reg));
                write_uleb128(&mut eh, u64::from(r.cfa_off.max(0) as u32));
                cur_reg = r.cfa_reg;
                cur_off = r.cfa_off;
            } else if r.cfa_off != cur_off {
                eh.push(0x0e); // DW_CFA_def_cfa_offset
                write_uleb128(&mut eh, u64::from(r.cfa_off.max(0) as u32));
                cur_off = r.cfa_off;
            }
            if r.saved > cur_saved {
                let emit_end = if is_a64 { saves.len() } else { r.saved as usize };
                let emit_start = if is_a64 { 0 } else { cur_saved as usize };
                for sv in saves.iter().take(emit_end).skip(emit_start) {
                    if sv.dwarf_reg < 64 {
                        eh.push(0x80 | sv.dwarf_reg); // DW_CFA_offset (short form)
                    } else {
                        eh.push(0x05); // DW_CFA_offset_extended
                        write_uleb128(&mut eh, u64::from(sv.dwarf_reg));
                    }
                    let fact = (-i64::from(sv.cfa_off) / 8).max(0) as u64;
                    write_uleb128(&mut eh, fact);
                }
                cur_saved = r.saved;
            } else if r.saved < cur_saved && !is_a64 {
                for k in r.saved..cur_saved {
                    if let Some(sv) = saves.get(k as usize) {
                        eh.push(0xc0 | sv.dwarf_reg); // DW_CFA_restore
                    }
                }
                cur_saved = r.saved;
            }
        }

        pad_align_8(&mut eh, fde_start);
        let fde_len = (eh.len() - fde_start - 4) as u32;
        patch_u32(&mut eh, fde_start, fde_len);

        if is_macho {
            cu_entries.push((fi.sym_id, fn_len, if lsda_sym.is_some() { pers_sym_opt } else { None }, lsda_sym, fde_start as u32));
        }
        fde_idx += 1;
    }

    let eh_base = obj.append_section_data(eh_sec, &eh, 8);
    if is_macho {
        for (field_off, fsym) in fde_field_syms {
            obj.symbol_mut(fsym).value = eh_base + field_off;
        }
        // Sort descending by offset so object::write::macho's need_reverse() stays false,
        // guaranteeing every pair is written as [SUBTRACTOR(field_sym), UNSIGNED(target_sym)].
        macho_sub_relocs.sort_by(|a, b| b.0.cmp(&a.0));
        for (field_off, target_sym, field_sym) in macho_sub_relocs {
            obj.add_relocation(
                eh_sec,
                Relocation {
                    offset: eh_base + field_off,
                    symbol: field_sym,
                    addend: 0,
                    flags: RelocationFlags::MachO {
                        r_type: macho::ARM64_RELOC_SUBTRACTOR,
                        r_pcrel: false,
                        r_length: 3,
                    },
                },
            )
            .map_err(|e| format!("add Mach-O eh_frame SUBTRACTOR failed: {e}"))?;
            obj.add_relocation(
                eh_sec,
                Relocation {
                    offset: eh_base + field_off,
                    symbol: target_sym,
                    addend: 0,
                    flags: RelocationFlags::MachO {
                        r_type: macho::ARM64_RELOC_UNSIGNED,
                        r_pcrel: false,
                        r_length: 3,
                    },
                },
            )
            .map_err(|e| format!("add Mach-O eh_frame UNSIGNED failed: {e}"))?;
        }
        // Emit personality reloc last (smallest offset, keeping descending order intact).
        if let Some((off, psym)) = macho_pers_reloc {
            obj.add_relocation(
                eh_sec,
                Relocation {
                    offset: eh_base + off,
                    symbol: psym,
                    addend: 0,
                    flags: RelocationFlags::MachO {
                        r_type: macho::ARM64_RELOC_POINTER_TO_GOT,
                        r_pcrel: true,
                        r_length: 2,
                    },
                },
            )
            .map_err(|e| format!("add Mach-O personality reloc failed: {e}"))?;
        }

        // Emit __LD,__compact_unwind with UNWIND_ARM64_MODE_DWARF (0x03000000 | fde_off)
        // so Apple ld64 reliably connects DWARF FDEs & LSDAs to libunwind!
        if !cu_entries.is_empty() {
            let cu_sec = obj.add_section(
                b"__LD".to_vec(),
                b"__compact_unwind".to_vec(),
                SectionKind::Metadata,
            );
            obj.section_mut(cu_sec).flags = SectionFlags::MachO {
                flags: 0x0200_0000, // S_ATTR_DEBUG
            };
            let u64_reloc = RelocationFlags::MachO {
                r_type: macho::ARM64_RELOC_UNSIGNED,
                r_pcrel: false,
                r_length: 3,
            };
            for (fn_sym, fn_len, pers_opt, lsda_opt, fde_off) in cu_entries {
                let mut rec = [0u8; 32];
                // +0x08: u32 length
                rec[8..12].copy_from_slice(&fn_len.to_le_bytes());
                // +0x0c: u32 encoding = UNWIND_ARM64_MODE_DWARF (0x03000000; offset 0 in .o)
                let _ = fde_off;
                let enc: u32 = 0x0300_0000u32;
                rec[12..16].copy_from_slice(&enc.to_le_bytes());
                let off = obj.append_section_data(cu_sec, &rec, 8);
                obj.add_relocation(
                    cu_sec,
                    Relocation {
                        offset: off,
                        symbol: fn_sym,
                        addend: 0,
                        flags: u64_reloc,
                    },
                )
                .map_err(|e| format!("add compact_unwind fn reloc failed: {e}"))?;
                if let Some(ps) = pers_opt {
                    obj.add_relocation(
                        cu_sec,
                        Relocation {
                            offset: off + 16,
                            symbol: ps,
                            addend: 0,
                            flags: u64_reloc,
                        },
                    )
                    .map_err(|e| format!("add compact_unwind pers reloc failed: {e}"))?;
                }
                if let Some(ls) = lsda_opt {
                    obj.add_relocation(
                        cu_sec,
                        Relocation {
                            offset: off + 24,
                            symbol: ls,
                            addend: 0,
                            flags: u64_reloc,
                        },
                    )
                    .map_err(|e| format!("add compact_unwind lsda reloc failed: {e}"))?;
                }
            }
        }
    } else {
        let r_type = if is_a64 {
            elf::R_AARCH64_PREL32
        } else {
            elf::R_X86_64_PC32
        };
        for (off, sym, addend) in eh_elf_relocs {
            obj.add_relocation(
                eh_sec,
                Relocation {
                    offset: eh_base + off,
                    symbol: sym,
                    addend,
                    flags: RelocationFlags::Elf { r_type },
                },
            )
            .map_err(|e| format!("add .eh_frame reloc failed: {e}"))?;
        }
    }

    Ok(())
}

/// Build an Itanium C++ ABI LSDA (`.gcc_except_table` / `__gcc_except_tab`) covering `[entry_off .. fn_end)`.
/// Zero gaps: any range not in `sites` gets `(lp=0, action=0)` (propagate).
fn build_lsda(sites: &[FtlcEhSite], entry_off: u32, fn_end: u32) -> Vec<u8> {
    let has_catch = sites.iter().any(|s| s.kind == 1);
    let mut cs: Vec<u8> = Vec::with_capacity((sites.len() * 2 + 1) * 10);
    let mut cursor = entry_off;
    let total_len = fn_end.saturating_sub(entry_off);

    for s in sites {
        if s.call_start < cursor {
            continue;
        }
        if s.call_start > cursor {
            write_uleb128(&mut cs, u64::from(cursor - entry_off));
            write_uleb128(&mut cs, u64::from(s.call_start - cursor));
            write_uleb128(&mut cs, 0);
            write_uleb128(&mut cs, 0);
        }
        let lp_rel = s.lp_offset.saturating_sub(entry_off);
        let action = if s.kind == 1 { 1u64 } else { 0u64 };
        write_uleb128(&mut cs, u64::from(s.call_start - entry_off));
        write_uleb128(&mut cs, u64::from(s.call_end - s.call_start));
        write_uleb128(&mut cs, u64::from(lp_rel));
        write_uleb128(&mut cs, action);
        cursor = s.call_end;
    }
    if cursor < fn_end {
        write_uleb128(&mut cs, u64::from(cursor - entry_off));
        write_uleb128(&mut cs, u64::from(total_len - (cursor - entry_off)));
        write_uleb128(&mut cs, 0);
        write_uleb128(&mut cs, 0);
    }

    let mut out: Vec<u8> = Vec::with_capacity(16 + cs.len());
    out.push(0xff); // lp_start_enc = DW_EH_PE_omit
    if has_catch {
        out.push(0x9b); // ttype_enc = indirect | pcrel | sdata4 (matches rustc/LLVM)
        let action_tbl: [u8; 2] = [0x01, 0x00]; // type_filter=+1, next_offset=0
        let cs_enc_and_len = 1 + uleb128_len(cs.len() as u64) + cs.len();
        let min_off = cs_enc_and_len + action_tbl.len() + 4;
        // Solve for uleb128 byte length l in 1..=5 directly to avoid the 2-cycle oscillation
        // around cs_enc_and_len + action_tbl.len() in {16377, 16378, 16379}.
        let (ttype_off, pad) = (1..=5usize)
            .find_map(|l| {
                let before = 2 + l + cs_enc_and_len + action_tbl.len();
                let mut pad = (4 - (before % 4)) % 4;
                let mut cand = min_off + pad;
                while uleb128_len(cand as u64) < l {
                    pad += 4;
                    cand = min_off + pad;
                }
                if uleb128_len(cand as u64) == l {
                    Some((cand, pad))
                } else {
                    None
                }
            })
            .expect("LSDA ttype_off uleb128 fits in 5 bytes");
        write_uleb128(&mut out, ttype_off as u64);
        out.push(0x01); // call_site_enc = DW_EH_PE_uleb128
        write_uleb128(&mut out, cs.len() as u64);
        out.extend_from_slice(&cs);
        out.extend_from_slice(&action_tbl);
        out.resize(out.len() + pad, 0);
        // TType[1] = NULL (0x00000000) => catch-all (zero relocations!)
        out.extend_from_slice(&0u32.to_le_bytes());
    } else {
        out.push(0xff); // ttype_enc = DW_EH_PE_omit
        out.push(0x01); // call_site_enc = DW_EH_PE_uleb128
        write_uleb128(&mut out, cs.len() as u64);
        out.extend_from_slice(&cs);
    }
    out
}

#[allow(dead_code)]
fn _keep_patch_u64_used() {
    let mut b = [0u8; 8];
    patch_u64(&mut b, 0, 0);
}
