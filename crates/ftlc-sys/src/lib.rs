#![allow(non_camel_case_types)]

pub mod dwarf_eh;
pub mod obj_writer;

pub use dwarf_eh::DebugInfoMeta;

use libloading::Library;
use std::ffi::{c_char, c_double, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[repr(C)]
pub struct FtlcMod {
    _private: [u8; 0],
}
#[repr(C)]
pub struct FtlcFn {
    _private: [u8; 0],
}
#[repr(C)]
pub struct FtlcBlock {
    _private: [u8; 0],
}
#[repr(C)]
pub struct FtlcInst {
    _private: [u8; 0],
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    None = 0,
    I8 = 1,
    I16 = 2,
    I32 = 3,
    I64 = 4,
    F64 = 5,
    V2F64 = 6,
    F32 = 7,
    V128 = 8,
    V256 = 9,
    V512 = 10,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add = 0,
    Sub,
    Mul,
    SDiv,
    UDiv,
    SRem,
    URem,
    And,
    Or,
    Xor,
    Shl,
    Sar,
    Shr,
    MulHS,
    MulHU,
    Rotl,
    Eq,
    Ne,
    Slt,
    Sle,
    Sgt,
    Sge,
    Ult,
    Ule,
    Ugt,
    Uge,
    FAdd,
    FSub,
    FMul,
    FDiv,
    FMin,
    FMax,
    FCopySign,
    FEq,
    FNe,
    FLt,
    FLe,
    FGt,
    FGe,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg = 0,
    Not,
    Bswap,
    Clz,
    Ctz,
    Popcnt,
    FNeg,
    FSqrt,
    FAbs,
    SExt,
    ZExt,
    Trunc,
    SIToF,
    UIToF,
    FToSI,
    FExt,
    FTrunc,
    Bitcast,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OvfKind {
    AddSigned = 0,
    SubSigned = 1,
    MulSigned = 2,
    AddUnsigned = 4,
    SubUnsigned = 5,
    MulUnsigned = 6,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AtomicOp {
    Load = 0,
    Store = 1,
    Xchg = 2,
    Xadd = 3,
    And = 4,
    Or = 5,
    Xor = 6,
    Nand = 7,
    Cas = 8,
    Fence = 9,
    Pause = 10,
    Cas16 = 11,
    StoreRelease = 12,
}

pub const RELOC_CALL_REL32: u8 = 0;
pub const RELOC_PC32: u8 = 1;
pub const RELOC_GOTPCREL: u8 = 2;
pub const RELOC_ABS64: u8 = 3;
pub const RELOC_GOTTPOFF: u8 = 4;
pub const RELOC_A64_CALL26: u8 = 5;
pub const RELOC_A64_ADR_PAGE21: u8 = 6;
pub const RELOC_A64_ADD_LO12: u8 = 7;
pub const RELOC_A64_GOT_PAGE21: u8 = 8;
pub const RELOC_A64_GOT_LO12: u8 = 9;
pub const RELOC_A64_TLVP_PAGE21: u8 = 10;
pub const RELOC_A64_TLVP_LO12: u8 = 11;
pub const RELOC_A64_TLSDESC_PAGE21: u8 = 12;
pub const RELOC_A64_TLSDESC_LO12: u8 = 13;
pub const RELOC_A64_TLSDESC_ADD: u8 = 14;
pub const RELOC_A64_TLSDESC_CALL: u8 = 15;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ObjFormat {
    ElfX86_64,
    ElfAArch64,
    MachOAArch64,
}

impl ObjFormat {
    pub fn host() -> Self {
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Self::MachOAArch64
        } else if cfg!(target_arch = "aarch64") {
            Self::ElfAArch64
        } else {
            Self::ElfX86_64
        }
    }

    pub fn is_macho(self) -> bool {
        matches!(self, Self::MachOAArch64)
    }

    pub fn is_aarch64(self) -> bool {
        matches!(self, Self::ElfAArch64 | Self::MachOAArch64)
    }
}

pub const TARGET_FUNC: u8 = 0;
pub const TARGET_EXTERN_FUNC: u8 = 1;
pub const TARGET_GLOBAL: u8 = 2;
pub const TARGET_STRING: u8 = 3;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct FtlcLineEntry {
    pub offset: u32,
    pub loc_id: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct FtlcCfiRow {
    pub at: u32,
    pub cfa_off: i32,
    pub cfa_reg: u8,
    pub saved: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct FtlcCfiSave {
    pub dwarf_reg: u8,
    pub cfa_off: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct FtlcEhSite {
    pub call_start: u32,
    pub call_end: u32,
    pub lp_offset: u32,
    pub kind: u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct FtlcFuncSym {
    pub name: *const c_char,
    pub link_section: *const c_char,
    pub offset: u64,
    pub size: u64,
    pub span_offset: u64,
    pub entry_offset: u32,
    pub align: u32,
    pub fold_target: i32,
    pub exported: u8,
    pub is_used: u8,
    pub has_cfi: u8,
    pub decl_loc: u32,
    pub lines_start: u32,
    pub n_lines: u32,
    pub cfi_start: u32,
    pub n_cfi: u32,
    pub saves_start: u32,
    pub n_saves: u32,
    pub eh_start: u32,
    pub n_eh: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct FtlcGlobalReloc {
    pub offset: u32,
    pub target_kind: u8,
    pub target_index: i32,
    pub target_name: *const c_char,
    pub addend: i64,
}

#[repr(C)]
#[derive(Debug)]
pub struct FtlcGlobalSym {
    pub name: *const c_char,
    pub link_section: *const c_char,
    pub data: *const u8,
    pub size: u32,
    pub align: u32,
    pub is_ro: u8,
    pub is_zero: u8,
    pub is_tls: u8,
    pub exported: u8,
    pub is_extern: u8,
    pub is_used: u8,
    pub is_func_ref: u8,
    pub func_ref_name: *const c_char,
    pub func_ref_extern: u8,
    pub relocs: *const FtlcGlobalReloc,
    pub n_relocs: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct FtlcStringSym {
    pub data: *const u8,
    pub size: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct FtlcCodeReloc {
    pub offset: u32,
    pub kind: u8,
    pub target_kind: u8,
    pub target_index: i32,
    pub target_name: *const c_char,
    pub addend: i64,
}

#[repr(C)]
#[derive(Debug)]
pub struct FtlcObjResult {
    pub code: *const u8,
    pub code_size: usize,
    pub code_align: u32,
    pub funcs: *const FtlcFuncSym,
    pub n_funcs: usize,
    pub globals: *const FtlcGlobalSym,
    pub n_globals: usize,
    pub strings: *const FtlcStringSym,
    pub n_strings: usize,
    pub relocs: *const FtlcCodeReloc,
    pub n_relocs: usize,
    pub line_entries: *const FtlcLineEntry,
    pub n_line_entries: usize,
    pub cfi_rows: *const FtlcCfiRow,
    pub n_cfi_rows: usize,
    pub cfi_saves: *const FtlcCfiSave,
    pub n_cfi_saves: usize,
    pub eh_sites: *const FtlcEhSite,
    pub n_eh_sites: usize,
    pub personality_sym: *const c_char,
    pub internal_handle: *mut c_void,
}

pub struct FtlcApi {
    _lib: Library,
    pub mod_new: unsafe extern "C" fn() -> *mut FtlcMod,
    pub mod_free: unsafe extern "C" fn(*mut FtlcMod),
    pub mod_set_isa: unsafe extern "C" fn(*mut FtlcMod, c_int, c_int, c_int),
    pub mod_set_a64_isa: unsafe extern "C" fn(*mut FtlcMod, c_int, c_int, c_int, c_int),
    pub mod_set_debug_options: unsafe extern "C" fn(*mut FtlcMod, c_int, c_int, *const c_char),
    pub mod_dump_ir: unsafe extern "C" fn(*mut FtlcMod),
    pub mod_add_global: unsafe extern "C" fn(
        *mut FtlcMod, *const c_char, *const u8, u32, u32, c_int, c_int, c_int, c_int,
    ) -> i32,
    pub mod_add_tls_global: unsafe extern "C" fn(
        *mut FtlcMod, *const c_char, *const u8, u32, u32, c_int, c_int, c_int,
    ) -> i32,
    pub mod_add_func_addr_global: unsafe extern "C" fn(*mut FtlcMod, *mut FtlcFn) -> i32,
    pub global_add_reloc_global: unsafe extern "C" fn(*mut FtlcMod, i32, u32, i32, i64),
    pub global_add_reloc_func: unsafe extern "C" fn(*mut FtlcMod, i32, u32, *mut FtlcFn, i64),
    pub mod_add_string: unsafe extern "C" fn(*mut FtlcMod, *const u8, usize) -> i32,
    pub mod_add_func: unsafe extern "C" fn(
        *mut FtlcMod, *const c_char, u8, *const u8, usize, c_int, c_int,
    ) -> *mut FtlcFn,
    pub func_set_inline_hint: unsafe extern "C" fn(*mut FtlcFn, c_int, c_int),
    pub func_set_sret_size: unsafe extern "C" fn(*mut FtlcFn, u32),
    pub func_set_a64_sret: unsafe extern "C" fn(*mut FtlcFn),
    pub func_set_param_attrs: unsafe extern "C" fn(*mut FtlcFn, i32, c_int, u32, c_int, c_int),
    pub func_set_param_align_even: unsafe extern "C" fn(*mut FtlcFn, i32),
    pub func_set_link_section: unsafe extern "C" fn(*mut FtlcMod, *mut FtlcFn, *const c_char, c_int),
    pub global_set_link_section: unsafe extern "C" fn(*mut FtlcMod, i32, *const c_char, c_int),
    pub block_set_cold: unsafe extern "C" fn(*mut FtlcBlock, c_int),
    pub block_set_handler: unsafe extern "C" fn(*mut FtlcBlock),
    pub func_set_decl_loc: unsafe extern "C" fn(*mut FtlcFn, u32),
    pub func_set_cur_loc: unsafe extern "C" fn(*mut FtlcFn, u32),
    pub func_add_eh_edge: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcInst, *mut FtlcBlock, u8),
    pub emit_eh_edge_check: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock) -> *mut FtlcInst,
    pub emit_eh_exc_ptr: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock) -> *mut FtlcInst,
    pub inst_set_flags: unsafe extern "C" fn(*mut FtlcInst, u8, c_int, c_int),
    pub func_add_block: unsafe extern "C" fn(*mut FtlcFn) -> *mut FtlcBlock,
    pub emit_const: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, i64) -> *mut FtlcInst,
    pub emit_fconst: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, c_double) -> *mut FtlcInst,
    pub emit_arg: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, i32) -> *mut FtlcInst,
    pub emit_alloca: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, i64, u32) -> *mut FtlcInst,
    pub emit_entry_alloca: unsafe extern "C" fn(*mut FtlcFn, i64, u32) -> *mut FtlcInst,
    pub emit_global_addr: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, i32) -> *mut FtlcInst,
    pub emit_str_addr: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, i32) -> *mut FtlcInst,
    pub emit_load: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, u8, c_int, *mut FtlcInst, u32,
    ) -> *mut FtlcInst,
    pub emit_store: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, *mut FtlcInst, u32),
    pub emit_binop: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, u8, *mut FtlcInst, *mut FtlcInst,
    ) -> *mut FtlcInst,
    pub emit_unop: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, u8, *mut FtlcInst) -> *mut FtlcInst,
    pub emit_fround: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, i32, *mut FtlcInst) -> *mut FtlcInst,
    pub emit_ovf: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, *mut FtlcInst,
    ) -> *mut FtlcInst,
    pub emit_select: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, *mut FtlcInst, *mut FtlcInst,
    ) -> *mut FtlcInst,
    pub emit_memcopy: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, *mut FtlcInst, *mut FtlcInst, i64, u32),
    pub emit_call: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, *mut FtlcFn, u8, *const *mut FtlcInst, usize,
    ) -> *mut FtlcInst,
    pub emit_call_indirect: unsafe extern "C" fn(
        *mut FtlcMod, *mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, *const *mut FtlcInst, usize,
    ) -> *mut FtlcInst,
    pub emit_call_indirect_stack: unsafe extern "C" fn(
        *mut FtlcMod, *mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, *const *mut FtlcInst, usize, u64,
    ) -> *mut FtlcInst,
    pub emit_call_indirect_a64: unsafe extern "C" fn(
        *mut FtlcMod, *mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, *const *mut FtlcInst, usize, u64, u64, c_int,
    ) -> *mut FtlcInst,
    pub emit_call_hi: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst) -> *mut FtlcInst,
    pub emit_call_ret_reg: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst, u32) -> *mut FtlcInst,
    pub emit_gop: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, i64, *mut FtlcInst, *mut FtlcInst) -> *mut FtlcInst,
    pub emit_rdtsc: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock) -> *mut FtlcInst,
    pub emit_phi: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8) -> *mut FtlcInst,
    pub phi_add_incoming: unsafe extern "C" fn(*mut FtlcInst, *mut FtlcInst),
    pub emit_atomic: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, u32, u8, *mut FtlcInst, *mut FtlcInst, *mut FtlcInst,
    ) -> *mut FtlcInst,
    pub emit_syscall: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, *const *mut FtlcInst, usize,
    ) -> *mut FtlcInst,
    pub emit_vbinop: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, u8, u8, *mut FtlcInst, *mut FtlcInst,
    ) -> *mut FtlcInst,
    pub emit_vop: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, u8, u8, i64, *const *mut FtlcInst, usize,
    ) -> *mut FtlcInst,
    pub emit_vtoint: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, i64, *mut FtlcInst) -> *mut FtlcInst,
    pub emit_vsplat: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, u8, i64, *mut FtlcInst) -> *mut FtlcInst,
    pub emit_br: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, *mut FtlcBlock),
    pub emit_condbr: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, *mut FtlcInst, *mut FtlcBlock, *mut FtlcBlock),
    pub emit_switch: unsafe extern "C" fn(
        *mut FtlcFn, *mut FtlcBlock, *mut FtlcInst, *mut FtlcBlock, *const u64, *const *mut FtlcBlock, usize,
    ),
    pub emit_ret_void: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock),
    pub emit_ret: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, *mut FtlcInst),
    pub emit_ret2: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, *mut FtlcInst, *mut FtlcInst),
    pub emit_ret_multi: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, *const *mut FtlcInst, usize),
    pub emit_unreachable: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock),
    pub mod_compile: unsafe extern "C" fn(*mut FtlcMod, c_int, *mut FtlcObjResult) -> c_int,
    pub mod_compile_to_fd: unsafe extern "C" fn(*mut FtlcMod, c_int, c_int) -> c_int,
    pub obj_result_free: unsafe extern "C" fn(*mut FtlcObjResult),
}

unsafe impl Send for FtlcApi {}
unsafe impl Sync for FtlcApi {}

static GLOBAL_API: OnceLock<FtlcApi> = OnceLock::new();

#[cfg(unix)]
fn sibling_lib_dir() -> Option<PathBuf> {
    use std::ffi::CStr;
    #[repr(C)]
    struct DlInfo {
        dli_fname: *const c_char,
        dli_fbase: *mut c_void,
        dli_sname: *const c_char,
        dli_saddr: *mut c_void,
    }
    extern "C" {
        fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
    }
    unsafe {
        let mut info = DlInfo {
            dli_fname: std::ptr::null(),
            dli_fbase: std::ptr::null_mut(),
            dli_sname: std::ptr::null(),
            dli_saddr: std::ptr::null_mut(),
        };
        if dladdr(sibling_lib_dir as *const c_void, &mut info) != 0 && !info.dli_fname.is_null() {
            let s = CStr::from_ptr(info.dli_fname).to_str().ok()?;
            return Path::new(s).parent().map(Path::to_path_buf);
        }
    }
    None
}

fn find_backend_lib() -> PathBuf {
    let lib_name = if cfg!(target_os = "macos") {
        "libftlc_backend.dylib"
    } else {
        "libftlc_backend.so"
    };
    if let Ok(p) = std::env::var("FTLC_BACKEND_LIB") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    #[cfg(unix)]
    if let Some(dir) = sibling_lib_dir() {
        let sibling = dir.join(lib_name);
        if sibling.exists() {
            return sibling;
        }
    }
    let rel = format!("build/{lib_name}");
    let rel_root = format!("../../build/{lib_name}");
    let candidates = [
        PathBuf::from(&rel),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel_root),
    ];
    for c in candidates {
        if c.exists() {
            return c;
        }
    }
    PathBuf::from(lib_name)
}

impl FtlcApi {
    pub fn global() -> &'static Self {
        GLOBAL_API.get_or_init(|| {
            let path = find_backend_lib();
            Self::load(&path).unwrap_or_else(|e| {
                panic!("Failed to load ftlc backend library from {}: {e}", path.display())
            })
        })
    }

    pub fn load(path: &Path) -> Result<Self, libloading::Error> {
        unsafe {
            let lib = Library::new(path)?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get($name)?
                };
            }
            Ok(Self {
                mod_new: sym!(b"ftlc_mod_new\0"),
                mod_free: sym!(b"ftlc_mod_free\0"),
                mod_set_isa: sym!(b"ftlc_mod_set_isa\0"),
                mod_set_a64_isa: sym!(b"ftlc_mod_set_a64_isa\0"),
                mod_set_debug_options: sym!(b"ftlc_mod_set_debug_options\0"),
                mod_dump_ir: sym!(b"ftlc_mod_dump_ir\0"),
                mod_add_global: sym!(b"ftlc_mod_add_global\0"),
                mod_add_tls_global: sym!(b"ftlc_mod_add_tls_global\0"),
                mod_add_func_addr_global: sym!(b"ftlc_mod_add_func_addr_global\0"),
                global_add_reloc_global: sym!(b"ftlc_global_add_reloc_global\0"),
                global_add_reloc_func: sym!(b"ftlc_global_add_reloc_func\0"),
                mod_add_string: sym!(b"ftlc_mod_add_string\0"),
                mod_add_func: sym!(b"ftlc_mod_add_func\0"),
                func_set_inline_hint: sym!(b"ftlc_func_set_inline_hint\0"),
                func_set_sret_size: sym!(b"ftlc_func_set_sret_size\0"),
                func_set_a64_sret: sym!(b"ftlc_func_set_a64_sret\0"),
                func_set_param_attrs: sym!(b"ftlc_func_set_param_attrs\0"),
                func_set_param_align_even: sym!(b"ftlc_func_set_param_align_even\0"),
                func_set_link_section: sym!(b"ftlc_func_set_link_section\0"),
                global_set_link_section: sym!(b"ftlc_global_set_link_section\0"),
                block_set_cold: sym!(b"ftlc_block_set_cold\0"),
                block_set_handler: sym!(b"ftlc_block_set_handler\0"),
                func_set_decl_loc: sym!(b"ftlc_func_set_decl_loc\0"),
                func_set_cur_loc: sym!(b"ftlc_func_set_cur_loc\0"),
                func_add_eh_edge: sym!(b"ftlc_func_add_eh_edge\0"),
                emit_eh_edge_check: sym!(b"ftlc_emit_eh_edge_check\0"),
                emit_eh_exc_ptr: sym!(b"ftlc_emit_eh_exc_ptr\0"),
                inst_set_flags: sym!(b"ftlc_inst_set_flags\0"),
                func_add_block: sym!(b"ftlc_func_add_block\0"),
                emit_const: sym!(b"ftlc_emit_const\0"),
                emit_fconst: sym!(b"ftlc_emit_fconst\0"),
                emit_arg: sym!(b"ftlc_emit_arg\0"),
                emit_alloca: sym!(b"ftlc_emit_alloca\0"),
                emit_entry_alloca: sym!(b"ftlc_emit_entry_alloca\0"),
                emit_global_addr: sym!(b"ftlc_emit_global_addr\0"),
                emit_str_addr: sym!(b"ftlc_emit_str_addr\0"),
                emit_load: sym!(b"ftlc_emit_load\0"),
                emit_store: sym!(b"ftlc_emit_store\0"),
                emit_binop: sym!(b"ftlc_emit_binop\0"),
                emit_unop: sym!(b"ftlc_emit_unop\0"),
                emit_fround: sym!(b"ftlc_emit_fround\0"),
                emit_ovf: sym!(b"ftlc_emit_ovf\0"),
                emit_select: sym!(b"ftlc_emit_select\0"),
                emit_memcopy: sym!(b"ftlc_emit_memcopy\0"),
                emit_call: sym!(b"ftlc_emit_call\0"),
                emit_call_indirect: sym!(b"ftlc_emit_call_indirect\0"),
                emit_call_indirect_stack: sym!(b"ftlc_emit_call_indirect_stack\0"),
                emit_call_indirect_a64: sym!(b"ftlc_emit_call_indirect_a64\0"),
                emit_call_hi: sym!(b"ftlc_emit_call_hi\0"),
                emit_call_ret_reg: sym!(b"ftlc_emit_call_ret_reg\0"),
                emit_gop: sym!(b"ftlc_emit_gop\0"),
                emit_rdtsc: sym!(b"ftlc_emit_rdtsc\0"),
                emit_phi: sym!(b"ftlc_emit_phi\0"),
                phi_add_incoming: sym!(b"ftlc_phi_add_incoming\0"),
                emit_atomic: sym!(b"ftlc_emit_atomic\0"),
                emit_syscall: sym!(b"ftlc_emit_syscall\0"),
                emit_vbinop: sym!(b"ftlc_emit_vbinop\0"),
                emit_vop: sym!(b"ftlc_emit_vop\0"),
                emit_vtoint: sym!(b"ftlc_emit_vtoint\0"),
                emit_vsplat: sym!(b"ftlc_emit_vsplat\0"),
                emit_br: sym!(b"ftlc_emit_br\0"),
                emit_condbr: sym!(b"ftlc_emit_condbr\0"),
                emit_switch: sym!(b"ftlc_emit_switch\0"),
                emit_ret_void: sym!(b"ftlc_emit_ret_void\0"),
                emit_ret: sym!(b"ftlc_emit_ret\0"),
                emit_ret2: sym!(b"ftlc_emit_ret2\0"),
                emit_ret_multi: sym!(b"ftlc_emit_ret_multi\0"),
                emit_unreachable: sym!(b"ftlc_emit_unreachable\0"),
                mod_compile: sym!(b"ftlc_mod_compile\0"),
                mod_compile_to_fd: sym!(b"ftlc_mod_compile_to_fd\0"),
                obj_result_free: sym!(b"ftlc_obj_result_free\0"),
                _lib: lib,
            })
        }
    }
}

/// Safe RAII wrapper around an FTLC IR Module.
pub struct Module {
    api: &'static FtlcApi,
    raw: *mut FtlcMod,
}

impl Module {
    pub fn new() -> Self {
        let api = FtlcApi::global();
        let raw = unsafe { (api.mod_new)() };
        Self { api, raw }
    }

    pub fn api(&self) -> &'static FtlcApi {
        self.api
    }

    pub fn raw(&self) -> *mut FtlcMod {
        self.raw
    }

    pub fn set_isa(&mut self, avx2: bool, fma: bool, popcnt: bool) {
        unsafe { (self.api.mod_set_isa)(self.raw, avx2 as c_int, fma as c_int, popcnt as c_int) };
    }

    pub fn set_a64_isa(&mut self, lse: bool, crc: bool, crypto: bool, is_macos: bool) {
        unsafe {
            (self.api.mod_set_a64_isa)(
                self.raw,
                lse as c_int,
                crc as c_int,
                crypto as c_int,
                is_macos as c_int,
            )
        };
    }

    pub fn set_debug_options(&mut self, emit_debug_lines: bool, emit_unwind_tables: bool, personality_sym: Option<&str>) {
        let c_pers = personality_sym.map(|s| CString::new(s).unwrap());
        let ptr = c_pers.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        unsafe {
            (self.api.mod_set_debug_options)(
                self.raw,
                emit_debug_lines as c_int,
                emit_unwind_tables as c_int,
                ptr,
            )
        };
    }

    pub fn dump_ir(&self) {
        unsafe { (self.api.mod_dump_ir)(self.raw) };
    }

    pub fn add_global(
        &mut self,
        name: &str,
        data: Option<&[u8]>,
        size: u32,
        align: u32,
        is_ro: bool,
        is_zero: bool,
        exported: bool,
        is_extern: bool,
    ) -> i32 {
        let c_name = CString::new(name).unwrap();
        let ptr = data.map_or(std::ptr::null(), |d| d.as_ptr());
        unsafe {
            (self.api.mod_add_global)(
                self.raw,
                c_name.as_ptr(),
                ptr,
                size,
                align,
                is_ro as c_int,
                is_zero as c_int,
                exported as c_int,
                is_extern as c_int,
            )
        }
    }

    pub fn add_tls_global(
        &mut self,
        name: &str,
        data: Option<&[u8]>,
        size: u32,
        align: u32,
        is_zero: bool,
        exported: bool,
        is_extern: bool,
    ) -> i32 {
        let c_name = CString::new(name).unwrap();
        let ptr = data.map_or(std::ptr::null(), |d| d.as_ptr());
        unsafe {
            (self.api.mod_add_tls_global)(
                self.raw,
                c_name.as_ptr(),
                ptr,
                size,
                align,
                is_zero as c_int,
                exported as c_int,
                is_extern as c_int,
            )
        }
    }

    pub fn add_func_addr_global(&mut self, target: *mut FtlcFn) -> i32 {
        unsafe { (self.api.mod_add_func_addr_global)(self.raw, target) }
    }

    pub fn global_add_reloc_global(&mut self, glob: i32, offset: u32, target: i32, addend: i64) {
        unsafe { (self.api.global_add_reloc_global)(self.raw, glob, offset, target, addend) };
    }

    pub fn global_add_reloc_func(&mut self, glob: i32, offset: u32, target: *mut FtlcFn, addend: i64) {
        unsafe { (self.api.global_add_reloc_func)(self.raw, glob, offset, target, addend) };
    }

    pub fn func_set_sret_size(&mut self, f: *mut FtlcFn, sret_size: u32) {
        unsafe { (self.api.func_set_sret_size)(f, sret_size) };
    }

    pub fn func_set_a64_sret(&mut self, f: *mut FtlcFn) {
        unsafe { (self.api.func_set_a64_sret)(f) };
    }

    pub fn func_set_param_attrs(&mut self, f: *mut FtlcFn, param_idx: i32, is_restrict: bool, deref_bytes: u32, is_nonnull: bool, is_on_stack: bool) {
        unsafe { (self.api.func_set_param_attrs)(f, param_idx, is_restrict as c_int, deref_bytes, is_nonnull as c_int, is_on_stack as c_int) };
    }

    pub fn func_set_param_align_even(&mut self, f: *mut FtlcFn, param_idx: i32) {
        unsafe { (self.api.func_set_param_align_even)(f, param_idx) };
    }

    pub fn func_set_link_section(&mut self, f: *mut FtlcFn, section: Option<&str>, is_used: bool) {
        let c_sec = section.map(|s| CString::new(s).unwrap());
        let ptr = c_sec.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        unsafe { (self.api.func_set_link_section)(self.raw, f, ptr, is_used as c_int) };
    }

    pub fn global_set_link_section(&mut self, glob_idx: i32, section: Option<&str>, is_used: bool) {
        let c_sec = section.map(|s| CString::new(s).unwrap());
        let ptr = c_sec.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        unsafe { (self.api.global_set_link_section)(self.raw, glob_idx, ptr, is_used as c_int) };
    }

    pub fn add_string(&mut self, bytes: &[u8]) -> i32 {
        unsafe { (self.api.mod_add_string)(self.raw, bytes.as_ptr(), bytes.len()) }
    }

    pub fn add_func(
        &mut self,
        name: &str,
        ret_ty: Ty,
        params: &[Ty],
        exported: bool,
        is_extern: bool,
    ) -> *mut FtlcFn {
        self.add_func_ex(name, ret_ty, params, if exported { 1 } else { 0 }, is_extern)
    }

    pub fn add_func_extern(
        &mut self,
        name: &str,
        ret_ty: Ty,
        params: &[Ty],
        variadic: bool,
    ) -> *mut FtlcFn {
        let c_name = CString::new(name).unwrap();
        let ptys: Vec<u8> = params.iter().map(|t| *t as u8).collect();
        unsafe {
            (self.api.mod_add_func)(
                self.raw,
                c_name.as_ptr(),
                ret_ty as u8,
                ptys.as_ptr(),
                ptys.len(),
                0,
                if variadic { 2 } else { 1 },
            )
        }
    }

    pub fn add_func_ex(
        &mut self,
        name: &str,
        ret_ty: Ty,
        params: &[Ty],
        export_kind: i32,
        is_extern: bool,
    ) -> *mut FtlcFn {
        let c_name = CString::new(name).unwrap();
        let ptys: Vec<u8> = params.iter().map(|t| *t as u8).collect();
        unsafe {
            (self.api.mod_add_func)(
                self.raw,
                c_name.as_ptr(),
                ret_ty as u8,
                ptys.as_ptr(),
                ptys.len(),
                export_kind as c_int,
                is_extern as c_int,
            )
        }
    }

    pub fn add_func_def_variadic(
        &mut self,
        name: &str,
        ret_ty: Ty,
        params: &[Ty],
        export_kind: i32,
        variadic: bool,
    ) -> *mut FtlcFn {
        let c_name = CString::new(name).unwrap();
        let ptys: Vec<u8> = params.iter().map(|t| *t as u8).collect();
        unsafe {
            (self.api.mod_add_func)(
                self.raw,
                c_name.as_ptr(),
                ret_ty as u8,
                ptys.as_ptr(),
                ptys.len(),
                export_kind as c_int,
                if variadic { -1 } else { 0 },
            )
        }
    }

    pub fn compile_to_elf_object(&mut self, opt_level: i32, debug_meta: Option<&DebugInfoMeta>) -> Result<Vec<u8>, String> {
        self.compile_to_object(opt_level, ObjFormat::ElfX86_64, debug_meta)
    }

    pub fn compile_to_object(&mut self, opt_level: i32, format: ObjFormat, debug_meta: Option<&DebugInfoMeta>) -> Result<Vec<u8>, String> {
        let mut res = std::mem::MaybeUninit::<FtlcObjResult>::zeroed();
        let rc = unsafe { (self.api.mod_compile)(self.raw, opt_level, res.as_mut_ptr()) };
        if rc != 0 {
            return Err(format!("ftlc_mod_compile returned {rc}"));
        }
        let mut res = unsafe { res.assume_init() };
        let bytes = obj_writer::write_object(&res, format, debug_meta);
        unsafe { (self.api.obj_result_free)(&mut res) };
        bytes
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub fn spawn_forked_compile(self, opt_level: i32, tmp_path: PathBuf) -> Result<ForkedCguJob, String> {
        use std::os::unix::io::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| format!("failed creating worker temp file {}: {e}", tmp_path.display()))?;
        let fd = file.as_raw_fd();
        let api = self.api;
        let raw = self.raw;
        let pid = unsafe { os_fork() };
        if pid < 0 {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err("fork() failed for parallel CGU worker".to_string());
        }
        if pid == 0 {
            unsafe {
                let rc = (api.mod_compile_to_fd)(raw, opt_level, fd);
                os__exit(if rc == 0 { 0 } else { 1 });
            }
        }
        // Parent drops its COW copy of the FTLC module immediately to free memory.
        drop(self);
        Ok(ForkedCguJob { pid, file, tmp_path, reaped_status: None })
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe extern "C" {
    #[link_name = "fork"]
    fn os_fork() -> c_int;
    #[link_name = "waitpid"]
    fn os_waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    #[link_name = "_exit"]
    fn os__exit(status: c_int) -> !;
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub struct ForkedCguJob {
    pid: c_int,
    file: std::fs::File,
    tmp_path: PathBuf,
    reaped_status: Option<c_int>,
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
impl ForkedCguJob {
    #[allow(dead_code)]
    pub fn pid(&self) -> c_int {
        self.pid
    }

    pub fn try_reap(&mut self) -> bool {
        if self.reaped_status.is_some() {
            return true;
        }
        let mut status: c_int = 0;
        let r = unsafe { os_waitpid(self.pid, &mut status, 1 /* WNOHANG */) };
        if r == self.pid {
            self.reaped_status = Some(status);
            true
        } else {
            false
        }
    }

    pub fn finish(mut self, debug_meta: Option<&DebugInfoMeta>) -> Result<Vec<u8>, String> {
        use std::io::{Read, Seek, SeekFrom};
        let status = match self.reaped_status {
            Some(s) => s,
            None => {
                let mut s: c_int = 0;
                let waited = unsafe { os_waitpid(self.pid, &mut s, 0) };
                if waited < 0 {
                    let _ = std::fs::remove_file(&self.tmp_path);
                    return Err(format!("waitpid({}) failed", self.pid));
                }
                s
            }
        };
        let res = (|| {
            // WIFEXITED(s): (s & 0x7f) == 0, WEXITSTATUS(s): (s >> 8) & 0xff
            if (status & 0x7f) != 0 || ((status >> 8) & 0xff) != 0 {
                return Err(format!("forked FTLC worker {} failed (status={status:#x})", self.pid));
            }
            self.file
                .seek(SeekFrom::Start(0))
                .map_err(|e| format!("seek failed: {e}"))?;
            let mut buf = Vec::new();
            self.file
                .read_to_end(&mut buf)
                .map_err(|e| format!("read failed: {e}"))?;
            deserialize_and_write_elf(&buf, debug_meta)
        })();
        drop(self.file);
        let _ = std::fs::remove_file(&self.tmp_path);
        res
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn deserialize_and_write_elf(buf: &[u8], debug_meta: Option<&DebugInfoMeta>) -> Result<Vec<u8>, String> {
    let mut pos = 0usize;
    let need = |p: &mut usize, n: usize| -> Result<&[u8], String> {
        let end = p.checked_add(n).ok_or("stream overflow")?;
        if end > buf.len() {
            return Err("truncated FTLC worker stream".to_string());
        }
        let s = &buf[*p..end];
        *p = end;
        Ok(s)
    };
    let read_u8 = |p: &mut usize| Ok::<u8, String>(need(p, 1)?[0]);
    let read_u32 = |p: &mut usize| {
        let b = need(p, 4)?;
        Ok::<u32, String>(u32::from_ne_bytes(b.try_into().unwrap()))
    };
    let read_i32 = |p: &mut usize| {
        let b = need(p, 4)?;
        Ok::<i32, String>(i32::from_ne_bytes(b.try_into().unwrap()))
    };
    let read_u64 = |p: &mut usize| {
        let b = need(p, 8)?;
        Ok::<u64, String>(u64::from_ne_bytes(b.try_into().unwrap()))
    };
    let read_i64 = |p: &mut usize| {
        let b = need(p, 8)?;
        Ok::<i64, String>(i64::from_ne_bytes(b.try_into().unwrap()))
    };
    let read_cstr = |p: &mut usize, pool: &mut Vec<CString>| -> Result<usize, String> {
        let len = read_u32(p)? as usize;
        let bytes = need(p, len)?;
        let cs = CString::new(bytes).map_err(|_| "NUL in symbol string".to_string())?;
        let idx = pool.len();
        pool.push(cs);
        Ok(idx)
    };
    let read_opt_cstr = |p: &mut usize, pool: &mut Vec<CString>| -> Result<Option<usize>, String> {
        if read_u8(p)? == 0 {
            Ok(None)
        } else {
            Ok(Some(read_cstr(p, pool)?))
        }
    };

    let magic = read_u32(&mut pos)?;
    if magic != 0x46544C32u32 {
        return Err(format!("bad FTLC worker stream magic: {magic:#x}"));
    }
    let code_align = read_u32(&mut pos)?;
    let code_size = read_u64(&mut pos)? as usize;
    let n_funcs = read_u64(&mut pos)? as usize;
    let n_globals = read_u64(&mut pos)? as usize;
    let n_strings = read_u64(&mut pos)? as usize;
    let n_relocs = read_u64(&mut pos)? as usize;
    let n_line_entries = read_u64(&mut pos)? as usize;
    let n_cfi_rows = read_u64(&mut pos)? as usize;
    let n_cfi_saves = read_u64(&mut pos)? as usize;
    let n_eh_sites = read_u64(&mut pos)? as usize;
    let mut cstrs: Vec<CString> = Vec::new();
    let personality_sym = read_opt_cstr(&mut pos, &mut cstrs)?;
    let code_slice = need(&mut pos, code_size)?;

    struct OwnedFunc {
        offset: u64,
        size: u64,
        span_offset: u64,
        entry_offset: u32,
        align: u32,
        fold_target: i32,
        exported: u8,
        is_used: u8,
        has_cfi: u8,
        decl_loc: u32,
        lines_start: u32,
        n_lines: u32,
        cfi_start: u32,
        n_cfi: u32,
        saves_start: u32,
        n_saves: u32,
        eh_start: u32,
        n_eh: u32,
        name: usize,
        link_section: Option<usize>,
    }
    let mut ofuncs = Vec::with_capacity(n_funcs);
    for _ in 0..n_funcs {
        ofuncs.push(OwnedFunc {
            offset: read_u64(&mut pos)?,
            size: read_u64(&mut pos)?,
            span_offset: read_u64(&mut pos)?,
            entry_offset: read_u32(&mut pos)?,
            align: read_u32(&mut pos)?,
            fold_target: read_i32(&mut pos)?,
            exported: read_u8(&mut pos)?,
            is_used: read_u8(&mut pos)?,
            has_cfi: read_u8(&mut pos)?,
            decl_loc: read_u32(&mut pos)?,
            lines_start: read_u32(&mut pos)?,
            n_lines: read_u32(&mut pos)?,
            cfi_start: read_u32(&mut pos)?,
            n_cfi: read_u32(&mut pos)?,
            saves_start: read_u32(&mut pos)?,
            n_saves: read_u32(&mut pos)?,
            eh_start: read_u32(&mut pos)?,
            n_eh: read_u32(&mut pos)?,
            name: read_cstr(&mut pos, &mut cstrs)?,
            link_section: read_opt_cstr(&mut pos, &mut cstrs)?,
        });
    }

    struct OwnedGRel {
        offset: u32,
        target_kind: u8,
        target_index: i32,
        addend: i64,
        target_name: Option<usize>,
    }
    struct OwnedGlobal<'a> {
        size: u32,
        align: u32,
        is_ro: u8,
        is_zero: u8,
        is_tls: u8,
        exported: u8,
        is_extern: u8,
        is_used: u8,
        is_func_ref: u8,
        func_ref_extern: u8,
        data: &'a [u8],
        name: usize,
        link_section: Option<usize>,
        func_ref_name: Option<usize>,
        relocs: Vec<OwnedGRel>,
    }
    let mut oglobals = Vec::with_capacity(n_globals);
    for _ in 0..n_globals {
        let size = read_u32(&mut pos)?;
        let align = read_u32(&mut pos)?;
        let is_ro = read_u8(&mut pos)?;
        let is_zero = read_u8(&mut pos)?;
        let is_tls = read_u8(&mut pos)?;
        let exported = read_u8(&mut pos)?;
        let is_extern = read_u8(&mut pos)?;
        let is_used = read_u8(&mut pos)?;
        let is_func_ref = read_u8(&mut pos)?;
        let func_ref_extern = read_u8(&mut pos)?;
        let dlen = read_u32(&mut pos)? as usize;
        let data = need(&mut pos, dlen)?;
        let name = read_cstr(&mut pos, &mut cstrs)?;
        let link_section = read_opt_cstr(&mut pos, &mut cstrs)?;
        let func_ref_name = read_opt_cstr(&mut pos, &mut cstrs)?;
        let nr = read_u32(&mut pos)? as usize;
        let mut grels = Vec::with_capacity(nr);
        for _ in 0..nr {
            grels.push(OwnedGRel {
                offset: read_u32(&mut pos)?,
                target_kind: read_u8(&mut pos)?,
                target_index: read_i32(&mut pos)?,
                addend: read_i64(&mut pos)?,
                target_name: read_opt_cstr(&mut pos, &mut cstrs)?,
            });
        }
        oglobals.push(OwnedGlobal {
            size,
            align,
            is_ro,
            is_zero,
            is_tls,
            exported,
            is_extern,
            is_used,
            is_func_ref,
            func_ref_extern,
            data,
            name,
            link_section,
            func_ref_name,
            relocs: grels,
        });
    }

    let mut strings = Vec::with_capacity(n_strings);
    for _ in 0..n_strings {
        let size = read_u32(&mut pos)?;
        let data = need(&mut pos, size as usize)?;
        strings.push(FtlcStringSym {
            data: if data.is_empty() { std::ptr::null() } else { data.as_ptr() },
            size,
        });
    }

    struct OwnedRel {
        offset: u32,
        kind: u8,
        target_kind: u8,
        target_index: i32,
        addend: i64,
        target_name: Option<usize>,
    }
    let mut orels = Vec::with_capacity(n_relocs);
    for _ in 0..n_relocs {
        orels.push(OwnedRel {
            offset: read_u32(&mut pos)?,
            kind: read_u8(&mut pos)?,
            target_kind: read_u8(&mut pos)?,
            target_index: read_i32(&mut pos)?,
            addend: read_i64(&mut pos)?,
            target_name: read_opt_cstr(&mut pos, &mut cstrs)?,
        });
    }

    let line_bytes = need(&mut pos, n_line_entries * std::mem::size_of::<FtlcLineEntry>())?;
    let cfi_bytes = need(&mut pos, n_cfi_rows * std::mem::size_of::<FtlcCfiRow>())?;
    let saves_bytes = need(&mut pos, n_cfi_saves * std::mem::size_of::<FtlcCfiSave>())?;
    let eh_bytes = need(&mut pos, n_eh_sites * std::mem::size_of::<FtlcEhSite>())?;

    let mut line_entries = Vec::with_capacity(n_line_entries);
    if n_line_entries > 0 {
        unsafe {
            line_entries.set_len(n_line_entries);
            std::ptr::copy_nonoverlapping(
                line_bytes.as_ptr(),
                line_entries.as_mut_ptr() as *mut u8,
                line_bytes.len(),
            );
        }
    }
    let mut cfi_rows = Vec::with_capacity(n_cfi_rows);
    if n_cfi_rows > 0 {
        unsafe {
            cfi_rows.set_len(n_cfi_rows);
            std::ptr::copy_nonoverlapping(
                cfi_bytes.as_ptr(),
                cfi_rows.as_mut_ptr() as *mut u8,
                cfi_bytes.len(),
            );
        }
    }
    let mut cfi_saves = Vec::with_capacity(n_cfi_saves);
    if n_cfi_saves > 0 {
        unsafe {
            cfi_saves.set_len(n_cfi_saves);
            std::ptr::copy_nonoverlapping(
                saves_bytes.as_ptr(),
                cfi_saves.as_mut_ptr() as *mut u8,
                saves_bytes.len(),
            );
        }
    }
    let mut eh_sites = Vec::with_capacity(n_eh_sites);
    if n_eh_sites > 0 {
        unsafe {
            eh_sites.set_len(n_eh_sites);
            std::ptr::copy_nonoverlapping(
                eh_bytes.as_ptr(),
                eh_sites.as_mut_ptr() as *mut u8,
                eh_bytes.len(),
            );
        }
    }

    let cptr = |opt: Option<usize>| -> *const c_char {
        opt.map_or(std::ptr::null(), |i| cstrs[i].as_ptr())
    };
    let funcs: Vec<FtlcFuncSym> = ofuncs
        .iter()
        .map(|f| FtlcFuncSym {
            name: cstrs[f.name].as_ptr(),
            link_section: cptr(f.link_section),
            offset: f.offset,
            size: f.size,
            span_offset: f.span_offset,
            entry_offset: f.entry_offset,
            align: f.align,
            fold_target: f.fold_target,
            exported: f.exported,
            is_used: f.is_used,
            has_cfi: f.has_cfi,
            decl_loc: f.decl_loc,
            lines_start: f.lines_start,
            n_lines: f.n_lines,
            cfi_start: f.cfi_start,
            n_cfi: f.n_cfi,
            saves_start: f.saves_start,
            n_saves: f.n_saves,
            eh_start: f.eh_start,
            n_eh: f.n_eh,
        })
        .collect();
    let glob_rel_vecs: Vec<Vec<FtlcGlobalReloc>> = oglobals
        .iter()
        .map(|g| {
            g.relocs
                .iter()
                .map(|r| FtlcGlobalReloc {
                    offset: r.offset,
                    target_kind: r.target_kind,
                    target_index: r.target_index,
                    target_name: cptr(r.target_name),
                    addend: r.addend,
                })
                .collect()
        })
        .collect();
    let globals: Vec<FtlcGlobalSym> = oglobals
        .iter()
        .zip(glob_rel_vecs.iter())
        .map(|(g, rs)| FtlcGlobalSym {
            name: cstrs[g.name].as_ptr(),
            link_section: cptr(g.link_section),
            data: if g.data.is_empty() { std::ptr::null() } else { g.data.as_ptr() },
            size: g.size,
            align: g.align,
            is_ro: g.is_ro,
            is_zero: g.is_zero,
            is_tls: g.is_tls,
            exported: g.exported,
            is_extern: g.is_extern,
            is_used: g.is_used,
            is_func_ref: g.is_func_ref,
            func_ref_name: cptr(g.func_ref_name),
            func_ref_extern: g.func_ref_extern,
            relocs: if rs.is_empty() { std::ptr::null() } else { rs.as_ptr() },
            n_relocs: rs.len() as u32,
        })
        .collect();
    let relocs: Vec<FtlcCodeReloc> = orels
        .iter()
        .map(|r| FtlcCodeReloc {
            offset: r.offset,
            kind: r.kind,
            target_kind: r.target_kind,
            target_index: r.target_index,
            target_name: cptr(r.target_name),
            addend: r.addend,
        })
        .collect();

    let res = FtlcObjResult {
        code: if code_slice.is_empty() { std::ptr::null() } else { code_slice.as_ptr() },
        code_size,
        code_align,
        funcs: if funcs.is_empty() { std::ptr::null() } else { funcs.as_ptr() },
        n_funcs: funcs.len(),
        globals: if globals.is_empty() { std::ptr::null() } else { globals.as_ptr() },
        n_globals: globals.len(),
        strings: if strings.is_empty() { std::ptr::null() } else { strings.as_ptr() },
        n_strings: strings.len(),
        relocs: if relocs.is_empty() { std::ptr::null() } else { relocs.as_ptr() },
        n_relocs: relocs.len(),
        line_entries: if line_entries.is_empty() { std::ptr::null() } else { line_entries.as_ptr() },
        n_line_entries: line_entries.len(),
        cfi_rows: if cfi_rows.is_empty() { std::ptr::null() } else { cfi_rows.as_ptr() },
        n_cfi_rows: cfi_rows.len(),
        cfi_saves: if cfi_saves.is_empty() { std::ptr::null() } else { cfi_saves.as_ptr() },
        n_cfi_saves: cfi_saves.len(),
        eh_sites: if eh_sites.is_empty() { std::ptr::null() } else { eh_sites.as_ptr() },
        n_eh_sites: eh_sites.len(),
        personality_sym: cptr(personality_sym),
        internal_handle: std::ptr::null_mut(),
    };
    obj_writer::write_elf_object(&res, debug_meta)
}

impl Drop for Module {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.api.mod_free)(self.raw) };
        }
    }
}
