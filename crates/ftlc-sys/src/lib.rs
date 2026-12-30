#![allow(non_camel_case_types)]

pub mod obj_writer;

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

pub const TARGET_FUNC: u8 = 0;
pub const TARGET_EXTERN_FUNC: u8 = 1;
pub const TARGET_GLOBAL: u8 = 2;
pub const TARGET_STRING: u8 = 3;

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
    pub internal_handle: *mut c_void,
}

pub struct FtlcApi {
    _lib: Library,
    pub mod_new: unsafe extern "C" fn() -> *mut FtlcMod,
    pub mod_free: unsafe extern "C" fn(*mut FtlcMod),
    pub mod_set_isa: unsafe extern "C" fn(*mut FtlcMod, c_int, c_int, c_int),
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
    pub func_set_param_attrs: unsafe extern "C" fn(*mut FtlcFn, i32, c_int, u32, c_int),
    pub func_set_link_section: unsafe extern "C" fn(*mut FtlcMod, *mut FtlcFn, *const c_char, c_int),
    pub global_set_link_section: unsafe extern "C" fn(*mut FtlcMod, i32, *const c_char, c_int),
    pub block_set_cold: unsafe extern "C" fn(*mut FtlcBlock, c_int),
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
    pub emit_call_hi: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock, u8, *mut FtlcInst) -> *mut FtlcInst,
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
    pub emit_unreachable: unsafe extern "C" fn(*mut FtlcFn, *mut FtlcBlock),
    pub mod_compile: unsafe extern "C" fn(*mut FtlcMod, c_int, *mut FtlcObjResult) -> c_int,
    pub obj_result_free: unsafe extern "C" fn(*mut FtlcObjResult),
}

unsafe impl Send for FtlcApi {}
unsafe impl Sync for FtlcApi {}

static GLOBAL_API: OnceLock<FtlcApi> = OnceLock::new();

fn find_backend_lib() -> PathBuf {
    if let Ok(p) = std::env::var("FTLC_BACKEND_LIB") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    let candidates = [
        PathBuf::from("build/libftlc_backend.so"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/libftlc_backend.so"),
    ];
    for c in candidates {
        if c.exists() {
            return c;
        }
    }
    PathBuf::from("libftlc_backend.so")
}

impl FtlcApi {
    pub fn global() -> &'static Self {
        GLOBAL_API.get_or_init(|| {
            let path = find_backend_lib();
            Self::load(&path).unwrap_or_else(|e| {
                panic!("Failed to load libftlc_backend.so from {}: {e}", path.display())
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
                func_set_param_attrs: sym!(b"ftlc_func_set_param_attrs\0"),
                func_set_link_section: sym!(b"ftlc_func_set_link_section\0"),
                global_set_link_section: sym!(b"ftlc_global_set_link_section\0"),
                block_set_cold: sym!(b"ftlc_block_set_cold\0"),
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
                emit_call_hi: sym!(b"ftlc_emit_call_hi\0"),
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
                emit_unreachable: sym!(b"ftlc_emit_unreachable\0"),
                mod_compile: sym!(b"ftlc_mod_compile\0"),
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

    pub fn func_set_param_attrs(&mut self, f: *mut FtlcFn, param_idx: i32, is_restrict: bool, deref_bytes: u32, is_nonnull: bool) {
        unsafe { (self.api.func_set_param_attrs)(f, param_idx, is_restrict as c_int, deref_bytes, is_nonnull as c_int) };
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

    pub fn compile_to_elf_object(&mut self, opt_level: i32) -> Result<Vec<u8>, String> {
        let mut res = std::mem::MaybeUninit::<FtlcObjResult>::zeroed();
        let rc = unsafe { (self.api.mod_compile)(self.raw, opt_level, res.as_mut_ptr()) };
        if rc != 0 {
            return Err(format!("ftlc_mod_compile returned {rc}"));
        }
        let mut res = unsafe { res.assume_init() };
        let bytes = obj_writer::write_elf_object(&res);
        unsafe { (self.api.obj_result_free)(&mut res) };
        bytes
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.api.mod_free)(self.raw) };
        }
    }
}
