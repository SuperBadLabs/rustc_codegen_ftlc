use crate::{FtlcCfiRow, FtlcCfiSave, FtlcEhSite, FtlcFuncSym, FtlcLineEntry, FtlcObjResult};
use object::elf;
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

/// Emit DWARF v4 `.debug_line`, `.debug_ranges`, `.debug_abbrev`, and `.debug_info`.
pub fn emit_dwarf_sections(
    obj: &mut Object,
    res: &FtlcObjResult,
    func_infos: &[FuncSectionInfo<'_>],
    meta: &DebugInfoMeta,
) -> Result<(), String> {
    let line_entries: &[FtlcLineEntry] = if res.line_entries.is_null() || res.n_line_entries == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(res.line_entries, res.n_line_entries) }
    };

    let debug_line_sec = obj.add_section(vec![], b".debug_line".to_vec(), SectionKind::Debug);
    let debug_ranges_sec = obj.add_section(vec![], b".debug_ranges".to_vec(), SectionKind::Debug);
    let debug_abbrev_sec = obj.add_section(vec![], b".debug_abbrev".to_vec(), SectionKind::Debug);
    let debug_info_sec = obj.add_section(vec![], b".debug_info".to_vec(), SectionKind::Debug);

    let line_sym = obj.section_symbol(debug_line_sec);
    let ranges_sym = obj.section_symbol(debug_ranges_sec);
    let abbrev_sym = obj.section_symbol(debug_abbrev_sec);

    // ------------------------------------------------------------------
    // 1. .debug_line (DWARF v4)
    // ------------------------------------------------------------------
    let mut line_data: Vec<u8> = Vec::with_capacity(256 + line_entries.len() * 6);
    let mut line_relocs: Vec<(u64, SymbolId, i64)> = Vec::new();

    line_data.extend_from_slice(&0u32.to_le_bytes()); // unit_length placeholder (offset 0)
    line_data.extend_from_slice(&4u16.to_le_bytes()); // version = 4
    line_data.extend_from_slice(&0u32.to_le_bytes()); // header_length placeholder (offset 6)
    let hdr_start = line_data.len(); // 10
    line_data.push(1); // minimum_instruction_length
    line_data.push(1); // maximum_operations_per_instruction
    line_data.push(1); // default_is_stmt
    line_data.push((-5i8) as u8); // line_base
    line_data.push(14); // line_range
    line_data.push(13); // opcode_base
    // standard_opcode_lengths[1..=12]
    line_data.extend_from_slice(&[0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1]);

    // include_directories
    for dir in &meta.dirs {
        write_cstr(&mut line_data, dir);
    }
    line_data.push(0);

    // file_names (1-based)
    if meta.files.is_empty() {
        // Emit a sentinel entry so DWARF consumers never see an empty file table
        write_cstr(&mut line_data, &meta.cu_name);
        write_uleb128(&mut line_data, 0);
        write_uleb128(&mut line_data, 0);
        write_uleb128(&mut line_data, 0);
    } else {
        for (dir_idx, fname) in &meta.files {
            write_cstr(&mut line_data, fname);
            write_uleb128(&mut line_data, u64::from(*dir_idx));
            write_uleb128(&mut line_data, 0); // mtime
            write_uleb128(&mut line_data, 0); // length
        }
    }
    line_data.push(0);

    let hdr_len = (line_data.len() - hdr_start) as u32;
    patch_u32(&mut line_data, 6, hdr_len);

    // Line number program per function span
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
        let fn_sec_sym = obj.section_symbol(fi.sec);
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
                // DW_LNE_set_address (extended opcode len 9, op 2, u64 addr)
                line_data.push(0);
                write_uleb128(&mut line_data, 9);
                line_data.push(2);
                let addr_off = line_data.len() as u64;
                line_data.extend_from_slice(&0u64.to_le_bytes());
                line_relocs.push((addr_off, fn_sec_sym, fi.sec_off as i64));
                opened = true;
                cur_pc = 0;
            }
            if file_idx != cur_file {
                line_data.push(4); // DW_LNS_set_file
                write_uleb128(&mut line_data, u64::from(file_idx));
                cur_file = file_idx;
            }
            if line != cur_line {
                line_data.push(3); // DW_LNS_advance_line
                write_sleb128(&mut line_data, i64::from(line) - i64::from(cur_line));
                cur_line = line;
            }
            if col != cur_col {
                line_data.push(5); // DW_LNS_set_column
                write_uleb128(&mut line_data, u64::from(col));
                cur_col = col;
            }
            if ent.offset > cur_pc {
                line_data.push(2); // DW_LNS_advance_pc
                write_uleb128(&mut line_data, u64::from(ent.offset - cur_pc));
                cur_pc = ent.offset;
            }
            line_data.push(1); // DW_LNS_copy
        }
        if opened {
            if fn_size_u32 > cur_pc {
                line_data.push(2); // DW_LNS_advance_pc
                write_uleb128(&mut line_data, u64::from(fn_size_u32 - cur_pc));
            }
            // DW_LNE_end_sequence
            line_data.push(0);
            write_uleb128(&mut line_data, 1);
            line_data.push(1);
        }
    }

    let line_unit_len = (line_data.len() - 4) as u32;
    patch_u32(&mut line_data, 0, line_unit_len);
    let line_base = obj.append_section_data(debug_line_sec, &line_data, 1);
    for (off, sym, addend) in line_relocs {
        obj.add_relocation(
            debug_line_sec,
            Relocation {
                offset: line_base + off,
                symbol: sym,
                addend,
                flags: RelocationFlags::Elf { r_type: elf::R_X86_64_64 },
            },
        )
        .map_err(|e| format!("add .debug_line reloc failed: {e}"))?;
    }

    // ------------------------------------------------------------------
    // 2. .debug_ranges (covers disjoint .text.<fn> sections)
    // ------------------------------------------------------------------
    let mut ranges_data: Vec<u8> = Vec::with_capacity((func_infos.len() + 1) * 16);
    let mut ranges_relocs: Vec<(u64, SymbolId, i64)> = Vec::with_capacity(func_infos.len() * 2);
    for fi in func_infos {
        if fi.sym.size == 0 {
            continue;
        }
        let fn_sec_sym = obj.section_symbol(fi.sec);
        let lo_off = ranges_data.len() as u64;
        ranges_data.extend_from_slice(&0u64.to_le_bytes());
        ranges_relocs.push((lo_off, fn_sec_sym, (fi.sec_off + fi.sym.entry_offset as u64) as i64));
        let hi_off = ranges_data.len() as u64;
        ranges_data.extend_from_slice(&0u64.to_le_bytes());
        ranges_relocs.push((hi_off, fn_sec_sym, (fi.sec_off + fi.sym.size) as i64));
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
                flags: RelocationFlags::Elf { r_type: elf::R_X86_64_64 },
            },
        )
        .map_err(|e| format!("add .debug_ranges reloc failed: {e}"))?;
    }

    // ------------------------------------------------------------------
    // 3. .debug_abbrev (CU + Subprogram)
    // ------------------------------------------------------------------
    let mut abbrev: Vec<u8> = Vec::new();
    // Abbrev 1: DW_TAG_compile_unit (0x11), has children (1)
    write_uleb128(&mut abbrev, 1);
    write_uleb128(&mut abbrev, 0x11);
    abbrev.push(1);
    for &(attr, form) in &[
        (0x25u64, 0x08u64), // DW_AT_producer, DW_FORM_string
        (0x13, 0x05),       // DW_AT_language, DW_FORM_data2
        (0x03, 0x08),       // DW_AT_name, DW_FORM_string
        (0x1b, 0x08),       // DW_AT_comp_dir, DW_FORM_string
        (0x11, 0x01),       // DW_AT_low_pc, DW_FORM_addr (base address = 0 for .debug_ranges)
        (0x10, 0x17),       // DW_AT_stmt_list, DW_FORM_sec_offset
        (0x55, 0x17),       // DW_AT_ranges, DW_FORM_sec_offset
    ] {
        write_uleb128(&mut abbrev, attr);
        write_uleb128(&mut abbrev, form);
    }
    abbrev.push(0);
    abbrev.push(0);

    // Abbrev 2: DW_TAG_subprogram (0x2e), no children (0)
    write_uleb128(&mut abbrev, 2);
    write_uleb128(&mut abbrev, 0x2e);
    abbrev.push(0);
    for &(attr, form) in &[
        (0x03u64, 0x08u64), // DW_AT_name, DW_FORM_string
        (0x6e, 0x08),       // DW_AT_linkage_name, DW_FORM_string
        (0x11, 0x01),       // DW_AT_low_pc, DW_FORM_addr
        (0x12, 0x07),       // DW_AT_high_pc, DW_FORM_data8 (length)
        (0x3a, 0x0f),       // DW_AT_decl_file, DW_FORM_udata
        (0x3b, 0x0f),       // DW_AT_decl_line, DW_FORM_udata
    ] {
        write_uleb128(&mut abbrev, attr);
        write_uleb128(&mut abbrev, form);
    }
    abbrev.push(0);
    abbrev.push(0);
    abbrev.push(0); // end of abbrev table
    obj.append_section_data(debug_abbrev_sec, &abbrev, 1);

    // ------------------------------------------------------------------
    // 4. .debug_info (DWARF v4 CU + DW_TAG_subprogram per function)
    // ------------------------------------------------------------------
    let mut info: Vec<u8> = Vec::with_capacity(128 + func_infos.len() * 64);
    let mut info_relocs32: Vec<(u64, SymbolId, i64)> = Vec::new();
    let mut info_relocs64: Vec<(u64, SymbolId, i64)> = Vec::new();

    info.extend_from_slice(&0u32.to_le_bytes()); // unit_length placeholder
    info.extend_from_slice(&4u16.to_le_bytes()); // version = 4
    let abbrev_rel_off = info.len() as u64;
    info.extend_from_slice(&0u32.to_le_bytes()); // debug_abbrev_offset
    info_relocs32.push((abbrev_rel_off, abbrev_sym, 0));
    info.push(8); // address_size = 8

    // CU DIE (abbrev 1)
    write_uleb128(&mut info, 1);
    write_cstr(&mut info, &meta.producer);
    info.extend_from_slice(&0x001cu16.to_le_bytes()); // DW_LANG_Rust
    write_cstr(&mut info, &meta.cu_name);
    write_cstr(&mut info, &meta.comp_dir);
    info.extend_from_slice(&0u64.to_le_bytes()); // DW_AT_low_pc = 0
    let stmt_rel_off = info.len() as u64;
    info.extend_from_slice(&0u32.to_le_bytes()); // DW_AT_stmt_list
    info_relocs32.push((stmt_rel_off, line_sym, 0));
    let rng_rel_off = info.len() as u64;
    info.extend_from_slice(&0u32.to_le_bytes()); // DW_AT_ranges
    info_relocs32.push((rng_rel_off, ranges_sym, 0));

    // Subprogram DIEs
    for fi in func_infos {
        let f = fi.sym;
        if f.size <= f.entry_offset as u64 {
            continue;
        }
        let fn_sec_sym = obj.section_symbol(fi.sec);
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
        info_relocs64.push((pc_off, fn_sec_sym, (fi.sec_off + f.entry_offset as u64) as i64));
        info.extend_from_slice(&(f.size - f.entry_offset as u64).to_le_bytes());
        write_uleb128(&mut info, u64::from(decl_file));
        write_uleb128(&mut info, u64::from(decl_line));
    }
    info.push(0); // end of CU children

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
                flags: RelocationFlags::Elf { r_type: elf::R_X86_64_32 },
            },
        )
        .map_err(|e| format!("add .debug_info reloc32 failed: {e}"))?;
    }
    for (off, sym, addend) in info_relocs64 {
        obj.add_relocation(
            debug_info_sec,
            Relocation {
                offset: info_base + off,
                symbol: sym,
                addend,
                flags: RelocationFlags::Elf { r_type: elf::R_X86_64_64 },
            },
        )
        .map_err(|e| format!("add .debug_info reloc64 failed: {e}"))?;
    }

    Ok(())
}

/// Emit `.eh_frame` (`SHT_X86_64_UNWIND`), optional `.L_DW.ref.<personality>` in `.data.rel.ro`,
/// and per-function `.gcc_except_table.<fn>` Itanium LSDAs.
pub fn emit_eh_sections(
    obj: &mut Object,
    res: &FtlcObjResult,
    func_infos: &[FuncSectionInfo<'_>],
    get_personality_sym: &mut impl FnMut(&mut Object, &str) -> SymbolId,
) -> Result<(), String> {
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

    let eh_sec = obj.add_section(vec![], b".eh_frame".to_vec(), SectionKind::Elf(elf::SHT_X86_64_UNWIND));
    obj.section_mut(eh_sec).flags = SectionFlags::Elf {
        sh_flags: u64::from(elf::SHF_ALLOC),
    };

    let mut eh: Vec<u8> = Vec::with_capacity(64 + func_infos.len() * 48);
    let mut eh_pc32_relocs: Vec<(u64, SymbolId, i64)> = Vec::new();

    // CIE 0 ("zR") — for functions without an LSDA
    let cie0_start = eh.len();
    eh.extend_from_slice(&0u32.to_le_bytes()); // length placeholder
    eh.extend_from_slice(&0u32.to_le_bytes()); // CIE id = 0
    eh.push(1); // version = 1
    write_cstr(&mut eh, "zR");
    write_uleb128(&mut eh, 1); // code alignment factor
    write_sleb128(&mut eh, -8); // data alignment factor
    write_uleb128(&mut eh, 16); // return address reg (rip)
    write_uleb128(&mut eh, 1); // aug data len
    eh.push(0x1b); // FDE encoding: DW_EH_PE_pcrel | DW_EH_PE_sdata4
    // Initial instructions: DW_CFA_def_cfa rsp, 8; DW_CFA_offset rip, 1 (cfa-8)
    eh.push(0x0c);
    write_uleb128(&mut eh, 7);
    write_uleb128(&mut eh, 8);
    eh.push(0x80 | 16);
    write_uleb128(&mut eh, 1);
    pad_align_8(&mut eh, cie0_start);
    let cie0_len = (eh.len() - cie0_start - 4) as u32;
    patch_u32(&mut eh, cie0_start, cie0_len);

    // CIE 1 ("zPLR") — emitted only if any function has LSDA EH call sites
    let mut cie1_start: Option<usize> = None;
    if any_eh {
        let pers_name = if !res.personality_sym.is_null() {
            unsafe { std::ffi::CStr::from_ptr(res.personality_sym).to_str().unwrap_or("rust_eh_personality") }
        } else {
            "rust_eh_personality"
        };
        let pers_sym = get_personality_sym(obj, pers_name);
        // Emit local indirect slot .L_DW.ref.<pers> in .data.rel.ro so -shared links cleanly!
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
                flags: RelocationFlags::Elf { r_type: elf::R_X86_64_64 },
            },
        )
        .map_err(|e| format!("add DW.ref personality reloc failed: {e}"))?;

        let c1 = eh.len();
        eh.extend_from_slice(&0u32.to_le_bytes());
        eh.extend_from_slice(&0u32.to_le_bytes()); // CIE id = 0
        eh.push(1);
        write_cstr(&mut eh, "zPLR");
        write_uleb128(&mut eh, 1); // code align
        write_sleb128(&mut eh, -8); // data align
        write_uleb128(&mut eh, 16); // ra reg
        write_uleb128(&mut eh, 7); // aug data len: 1 + 4 + 1 + 1
        eh.push(0x9b); // personality enc: indirect | pcrel | sdata4
        let pers_rel_off = eh.len() as u64;
        eh.extend_from_slice(&0u32.to_le_bytes());
        eh_pc32_relocs.push((pers_rel_off, ref_sym, 0));
        eh.push(0x1b); // LSDA enc: pcrel | sdata4
        eh.push(0x1b); // FDE enc: pcrel | sdata4
        // Initial instructions
        eh.push(0x0c);
        write_uleb128(&mut eh, 7);
        write_uleb128(&mut eh, 8);
        eh.push(0x80 | 16);
        write_uleb128(&mut eh, 1);
        pad_align_8(&mut eh, c1);
        let c1_len = (eh.len() - c1 - 4) as u32;
        patch_u32(&mut eh, c1, c1_len);
        cie1_start = Some(c1);
    }

    // Emit one FDE per non-folded function with CFI or EH sites
    for fi in func_infos {
        let f = fi.sym;
        if (f.has_cfi == 0 && f.n_eh == 0) || f.size <= f.entry_offset as u64 {
            continue;
        }
        let fn_sec_sym = obj.section_symbol(fi.sec);
        let entry_off = f.entry_offset;
        let fn_size_u32 = f.size as u32;

        // Emit per-function .gcc_except_table.<fn> if it has EH call sites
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
                let lsda_sec_name = format!(".gcc_except_table.{}", fi.name);
                let lsda_sec = obj.add_section(vec![], lsda_sec_name.into_bytes(), SectionKind::ReadOnlyData);
                obj.append_section_data(lsda_sec, &lsda_bytes, 4);
                Some(obj.section_symbol(lsda_sec))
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
        eh.extend_from_slice(&0u32.to_le_bytes()); // length placeholder
        let cie_ptr_off = eh.len();
        let cie_ptr = (cie_ptr_off - target_cie) as u32;
        eh.extend_from_slice(&cie_ptr.to_le_bytes());

        let pc_begin_off = eh.len() as u64;
        eh.extend_from_slice(&0u32.to_le_bytes());
        eh_pc32_relocs.push((pc_begin_off, fn_sec_sym, (fi.sec_off + entry_off as u64) as i64));
        eh.extend_from_slice(&(fn_size_u32 - entry_off).to_le_bytes());

        if let Some(lsym) = lsda_sym {
            write_uleb128(&mut eh, 4); // aug data len = 4 (pcrel sdata4 LSDA ptr)
            let lsda_rel_off = eh.len() as u64;
            eh.extend_from_slice(&0u32.to_le_bytes());
            eh_pc32_relocs.push((lsda_rel_off, lsym, 0));
        } else {
            write_uleb128(&mut eh, 0); // aug data len = 0
        }

        // CFI row program (matches FTLC's dwarf.cpp frame_section)
        let cs = f.cfi_start as usize;
        let ce = cs.saturating_add(f.n_cfi as usize).min(cfi_rows.len());
        let ss = f.saves_start as usize;
        let se = ss.saturating_add(f.n_saves as usize).min(cfi_saves.len());
        let rows = &cfi_rows[cs..ce];
        let saves = &cfi_saves[ss..se];

        let mut cur_at = entry_off;
        let mut cur_off = 8i32;
        let mut cur_reg = 7u8; // dw_rsp
        let mut cur_saved = 0u8;

        for r in rows {
            if r.at < entry_off || r.at >= fn_size_u32 {
                continue;
            }
            if r.at > cur_at {
                let delta = r.at - cur_at;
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
                for k in cur_saved..r.saved {
                    if let Some(sv) = saves.get(k as usize) {
                        eh.push(0x80 | sv.dwarf_reg); // DW_CFA_offset
                        let fact = (-i64::from(sv.cfa_off) / 8).max(0) as u64;
                        write_uleb128(&mut eh, fact);
                    }
                }
            } else if r.saved < cur_saved {
                for k in r.saved..cur_saved {
                    if let Some(sv) = saves.get(k as usize) {
                        eh.push(0xc0 | sv.dwarf_reg); // DW_CFA_restore
                    }
                }
            }
            cur_saved = r.saved;
        }

        pad_align_8(&mut eh, fde_start);
        let fde_len = (eh.len() - fde_start - 4) as u32;
        patch_u32(&mut eh, fde_start, fde_len);
    }

    let eh_base = obj.append_section_data(eh_sec, &eh, 8);
    for (off, sym, addend) in eh_pc32_relocs {
        obj.add_relocation(
            eh_sec,
            Relocation {
                offset: eh_base + off,
                symbol: sym,
                addend,
                flags: RelocationFlags::Elf { r_type: elf::R_X86_64_PC32 },
            },
        )
        .map_err(|e| format!("add .eh_frame reloc failed: {e}"))?;
    }

    Ok(())
}

/// Build an Itanium C++ ABI LSDA (`.gcc_except_table.<fn>`) covering `[entry_off .. fn_end)`.
/// Zero gaps: any range not in `sites` gets `(lp=0, action=0)` (propagate).
fn build_lsda(sites: &[FtlcEhSite], entry_off: u32, fn_end: u32) -> Vec<u8> {
    let has_catch = sites.iter().any(|s| s.kind == 1);
    let mut cs: Vec<u8> = Vec::with_capacity((sites.len() * 2 + 1) * 10);
    let mut cursor = entry_off;
    let total_len = fn_end.saturating_sub(entry_off);

    for s in sites {
        if s.call_start < cursor {
            continue; // defensive skip if overlapping
        }
        if s.call_start > cursor {
            // Gap: propagate exception without landing pad
            write_uleb128(&mut cs, u64::from(cursor - entry_off));
            write_uleb128(&mut cs, u64::from(s.call_start - cursor));
            write_uleb128(&mut cs, 0);
            write_uleb128(&mut cs, 0);
        }
        let lp_rel = s.lp_offset.saturating_sub(entry_off);
        let action = if s.kind == 1 { 1u64 } else { 0u64 }; // 1 = catch-all, 0 = cleanup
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
        // Estimate TType base offset including 4-byte alignment padding before the TType table
        let mut ttype_off = cs_enc_and_len + action_tbl.len() + 4;
        // Align end of TType table relative to section start
        loop {
            let hdr_len = 2 + uleb128_len(ttype_off as u64);
            let before_ttype = hdr_len + cs_enc_and_len + action_tbl.len();
            let pad = (4 - (before_ttype % 4)) % 4;
            let new_off = cs_enc_and_len + action_tbl.len() + pad + 4;
            if new_off == ttype_off {
                write_uleb128(&mut out, ttype_off as u64);
                out.push(0x01); // call_site_enc = DW_EH_PE_uleb128
                write_uleb128(&mut out, cs.len() as u64);
                out.extend_from_slice(&cs);
                out.extend_from_slice(&action_tbl);
                out.resize(out.len() + pad, 0);
                // TType[1] = NULL (0x00000000) => catch-all (zero relocations!)
                out.extend_from_slice(&0u32.to_le_bytes());
                break;
            }
            ttype_off = new_off;
        }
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
