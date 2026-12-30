#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FtlcMod FtlcMod;
typedef struct FtlcFn FtlcFn;
typedef struct FtlcBlock FtlcBlock;
typedef struct FtlcInst FtlcInst;

/* Matches Ftl::IR::Ty */
enum FtlcTy {
    FTLC_TY_NONE  = 0,
    FTLC_TY_I8    = 1,
    FTLC_TY_I16   = 2,
    FTLC_TY_I32   = 3,
    FTLC_TY_I64   = 4,
    FTLC_TY_F64   = 5,
    FTLC_TY_V2F64 = 6,
    FTLC_TY_F32   = 7,
    FTLC_TY_V128  = 8,
    FTLC_TY_V256  = 9,
    FTLC_TY_V512  = 10,
};

/* Binary & unary opcodes exposed to MIR lowering */
enum FtlcBinOp {
    FTLC_BIN_ADD = 0,
    FTLC_BIN_SUB,
    FTLC_BIN_MUL,
    FTLC_BIN_SDIV,
    FTLC_BIN_UDIV,
    FTLC_BIN_SREM,
    FTLC_BIN_UREM,
    FTLC_BIN_AND,
    FTLC_BIN_OR,
    FTLC_BIN_XOR,
    FTLC_BIN_SHL,
    FTLC_BIN_SAR,
    FTLC_BIN_SHR,
    FTLC_BIN_MULHS,
    FTLC_BIN_MULHU,
    FTLC_BIN_ROTL,
    FTLC_BIN_EQ,
    FTLC_BIN_NE,
    FTLC_BIN_SLT,
    FTLC_BIN_SLE,
    FTLC_BIN_SGT,
    FTLC_BIN_SGE,
    FTLC_BIN_ULT,
    FTLC_BIN_ULE,
    FTLC_BIN_UGT,
    FTLC_BIN_UGE,
    FTLC_BIN_FADD,
    FTLC_BIN_FSUB,
    FTLC_BIN_FMUL,
    FTLC_BIN_FDIV,
    FTLC_BIN_FMIN,
    FTLC_BIN_FMAX,
    FTLC_BIN_FCOPYSIGN,
    FTLC_BIN_FEQ,
    FTLC_BIN_FNE,
    FTLC_BIN_FLT,
    FTLC_BIN_FLE,
    FTLC_BIN_FGT,
    FTLC_BIN_FGE,
};

enum FtlcUnOp {
    FTLC_UN_NEG = 0,
    FTLC_UN_NOT,
    FTLC_UN_BSWAP,
    FTLC_UN_CLZ,
    FTLC_UN_CTZ,
    FTLC_UN_POPCNT,
    FTLC_UN_FNEG,
    FTLC_UN_FSQRT,
    FTLC_UN_FABS,
    FTLC_UN_SEXT,
    FTLC_UN_ZEXT,
    FTLC_UN_TRUNC,
    FTLC_UN_SITO_F,
    FTLC_UN_UITO_F,
    FTLC_UN_FTO_SI,
    FTLC_UN_FEXT,
    FTLC_UN_FTRUNC,
    FTLC_UN_BITCAST,
};

enum FtlcOvfKind {
    FTLC_OVF_ADD_SIGNED   = 0,
    FTLC_OVF_SUB_SIGNED   = 1,
    FTLC_OVF_MUL_SIGNED   = 2,
    FTLC_OVF_ADD_UNSIGNED = 4,
    FTLC_OVF_SUB_UNSIGNED = 5,
    FTLC_OVF_MUL_UNSIGNED = 6,
};

enum FtlcAtomicOp {
    FTLC_ATOMIC_LOAD  = 0,
    FTLC_ATOMIC_STORE = 1,
    FTLC_ATOMIC_XCHG  = 2,
    FTLC_ATOMIC_XADD  = 3,
    FTLC_ATOMIC_AND   = 4,
    FTLC_ATOMIC_OR    = 5,
    FTLC_ATOMIC_XOR   = 6,
    FTLC_ATOMIC_NAND  = 7,
    FTLC_ATOMIC_CAS   = 8,
    FTLC_ATOMIC_FENCE = 9,
    FTLC_ATOMIC_PAUSE = 10,
    FTLC_ATOMIC_CAS16 = 11,
    FTLC_ATOMIC_STORE_RELEASE = 12,
};

/* Extracted object-file records consumed by Rust `object` crate */
enum FtlcRelocKind {
    FTLC_RELOC_CALL_REL32           = 0,  /* R_X86_64_PLT32 (addend -4) */
    FTLC_RELOC_PC32                 = 1,  /* R_X86_64_PC32  (addend -4 + reloc.addend) */
    FTLC_RELOC_GOTPCREL             = 2,  /* R_X86_64_GOTPCREL (addend -4) */
    FTLC_RELOC_ABS64                = 3,  /* R_X86_64_64 */
    FTLC_RELOC_GOTTPOFF             = 4,  /* R_X86_64_GOTTPOFF (addend -4) */
    FTLC_RELOC_A64_CALL26           = 5,  /* bl/b 26-bit PC-rel */
    FTLC_RELOC_A64_ADR_PAGE21       = 6,  /* adrp local data/rodata/string */
    FTLC_RELOC_A64_ADD_LO12         = 7,  /* add/ldst lo12 page offset */
    FTLC_RELOC_A64_GOT_PAGE21       = 8,  /* adrp GOT page */
    FTLC_RELOC_A64_GOT_LO12         = 9,  /* ldr GOT lo12 */
    FTLC_RELOC_A64_TLVP_PAGE21      = 10, /* macOS TLV adrp */
    FTLC_RELOC_A64_TLVP_LO12        = 11, /* macOS TLV ldr */
    FTLC_RELOC_A64_TLSDESC_PAGE21   = 12, /* Linux AArch64 TLSDESC adrp */
    FTLC_RELOC_A64_TLSDESC_LO12     = 13, /* Linux AArch64 TLSDESC ldr */
    FTLC_RELOC_A64_TLSDESC_ADD      = 14, /* Linux AArch64 TLSDESC add */
    FTLC_RELOC_A64_TLSDESC_CALL     = 15, /* Linux AArch64 TLSDESC blr */
};

enum FtlcTargetKind {
    FTLC_TARGET_FUNC        = 0, /* index into funcs[] (defined) or extern_funcs[] */
    FTLC_TARGET_EXTERN_FUNC = 1, /* target_name is external symbol name */
    FTLC_TARGET_GLOBAL      = 2, /* index into globals[] */
    FTLC_TARGET_STRING      = 3, /* index into strings[] */
};

typedef struct FtlcLineEntry {
    uint32_t offset; /* offset relative to function span_offset */
    uint32_t loc_id; /* 1-based caller DebugInfoMeta location index */
} FtlcLineEntry;

typedef struct FtlcCfiRow {
    uint32_t at;     /* offset relative to function span_offset */
    int32_t cfa_off;
    uint8_t cfa_reg;
    uint8_t saved;
} FtlcCfiRow;

typedef struct FtlcCfiSave {
    uint8_t dwarf_reg;
    int16_t cfa_off;
} FtlcCfiSave;

typedef struct FtlcEhSite {
    uint32_t call_start; /* offset relative to function span_offset */
    uint32_t call_end;   /* offset relative to function span_offset */
    uint32_t lp_offset;  /* offset relative to function span_offset */
    uint8_t kind;        /* 0=cleanup, 1=catch_all, 2=terminate */
} FtlcEhSite;

typedef struct FtlcFuncSym {
    const char* name;
    const char* link_section;
    uint64_t offset;       /* entry point offset in res->code (f->text_pos) */
    uint64_t size;         /* span byte length (0 if folded twin) */
    uint64_t span_offset;  /* start of function byte slice in res->code */
    uint32_t entry_offset; /* offset of symbol entry within span */
    uint32_t align;        /* required section alignment (>= 16) */
    int32_t fold_target;   /* -1 if own span; else index into funcs[] of canonical twin */
    uint8_t exported;      /* 0=internal, 1=global, 2=weak */
    uint8_t is_used;       /* 1 if #[used] / SHF_GNU_RETAIN */
    uint8_t has_cfi;       /* 1 if CFI rows/saves available */
    uint32_t decl_loc;     /* 1-based declaration loc_id (0 if none) */
    uint32_t lines_start;
    uint32_t n_lines;
    uint32_t cfi_start;
    uint32_t n_cfi;
    uint32_t saves_start;
    uint32_t n_saves;
    uint32_t eh_start;
    uint32_t n_eh;
} FtlcFuncSym;

typedef struct FtlcGlobalReloc {
    uint32_t offset;
    uint8_t target_kind; /* FTLC_TARGET_GLOBAL, FTLC_TARGET_STRING, FTLC_TARGET_FUNC, FTLC_TARGET_EXTERN_FUNC */
    int32_t target_index;
    const char* target_name;
    int64_t addend;
} FtlcGlobalReloc;

typedef struct FtlcGlobalSym {
    const char* name;
    const char* link_section;
    const uint8_t* data;
    uint32_t size;
    uint32_t align;
    uint8_t is_ro;
    uint8_t is_zero;
    uint8_t is_tls;
    uint8_t exported;
    uint8_t is_extern;
    uint8_t is_used;
    uint8_t is_func_ref; /* pseudo-global holding address of a Function */
    const char* func_ref_name;
    uint8_t func_ref_extern;
    const FtlcGlobalReloc* relocs;
    uint32_t n_relocs;
} FtlcGlobalSym;

typedef struct FtlcStringSym {
    const uint8_t* data;
    uint32_t size; /* includes trailing NUL */
} FtlcStringSym;

typedef struct FtlcCodeReloc {
    uint32_t offset;
    uint8_t kind;        /* FtlcRelocKind */
    uint8_t target_kind; /* FtlcTargetKind */
    int32_t target_index;
    const char* target_name;
    int64_t addend;
} FtlcCodeReloc;

typedef struct FtlcObjResult {
    const uint8_t* code;
    size_t code_size;
    uint32_t code_align;

    const FtlcFuncSym* funcs;
    size_t n_funcs;

    const FtlcGlobalSym* globals;
    size_t n_globals;

    const FtlcStringSym* strings;
    size_t n_strings;

    const FtlcCodeReloc* relocs;
    size_t n_relocs;

    const FtlcLineEntry* line_entries;
    size_t n_line_entries;

    const FtlcCfiRow* cfi_rows;
    size_t n_cfi_rows;

    const FtlcCfiSave* cfi_saves;
    size_t n_cfi_saves;

    const FtlcEhSite* eh_sites;
    size_t n_eh_sites;

    const char* personality_sym;

    void* internal_handle;
} FtlcObjResult;

/* Module API */
FtlcMod* ftlc_mod_new(void);
void ftlc_mod_free(FtlcMod* m);
void ftlc_mod_set_isa(FtlcMod* m, int enable_avx2, int enable_fma, int enable_popcnt);
void ftlc_mod_set_a64_isa(FtlcMod* m, int enable_lse, int enable_crc, int enable_crypto, int is_macos);
void ftlc_mod_set_debug_options(FtlcMod* m, int emit_debug_lines, int emit_unwind_tables, const char* personality_sym);
void ftlc_mod_dump_ir(FtlcMod* m);

/* Globals & strings */
int32_t ftlc_mod_add_global(
    FtlcMod* m, const char* name, const uint8_t* data, uint32_t size, uint32_t align,
    int is_ro, int is_zero, int exported, int is_extern
);
int32_t ftlc_mod_add_tls_global(
    FtlcMod* m, const char* name, const uint8_t* data, uint32_t size, uint32_t align,
    int is_zero, int exported, int is_extern
);
int32_t ftlc_mod_add_func_addr_global(FtlcMod* m, FtlcFn* target);
void ftlc_global_add_reloc_global(FtlcMod* m, int32_t glob_idx, uint32_t offset, int32_t target_glob, int64_t addend);
void ftlc_global_add_reloc_func(FtlcMod* m, int32_t glob_idx, uint32_t offset, FtlcFn* target_fn, int64_t addend);
int32_t ftlc_mod_add_string(FtlcMod* m, const uint8_t* data, size_t len);

/* Functions & blocks */
FtlcFn* ftlc_mod_add_func(
    FtlcMod* m, const char* name, uint8_t ret_ty, const uint8_t* param_tys, size_t n_params,
    int exported, int is_extern
);
void ftlc_func_set_inline_hint(FtlcFn* f, int always_inline, int no_inline);
void ftlc_func_set_sret_size(FtlcFn* f, uint32_t sret_size);
void ftlc_func_set_a64_sret(FtlcFn* f);
void ftlc_func_set_param_attrs(FtlcFn* f, int32_t param_idx, int is_restrict, uint32_t deref_bytes, int is_nonnull, int is_on_stack);
void ftlc_func_set_param_align_even(FtlcFn* f, int32_t param_idx);
void ftlc_func_set_link_section(FtlcMod* m, FtlcFn* f, const char* section, int is_used);
void ftlc_global_set_link_section(FtlcMod* m, int32_t glob_idx, const char* section, int is_used);
void ftlc_block_set_cold(FtlcBlock* b, int hard_cold);
void ftlc_block_set_handler(FtlcBlock* b);
void ftlc_func_set_decl_loc(FtlcFn* f, uint32_t loc_id);
void ftlc_func_set_cur_loc(FtlcFn* f, uint32_t loc_id);
void ftlc_func_add_eh_edge(FtlcFn* f, FtlcInst* call_inst, FtlcBlock* landing_bb, uint8_t kind);
FtlcInst* ftlc_emit_eh_edge_check(FtlcFn* f, FtlcBlock* b);
FtlcInst* ftlc_emit_eh_exc_ptr(FtlcFn* f, FtlcBlock* b);
void ftlc_inst_set_flags(FtlcInst* i, uint8_t tbaa, int nsw, int inbounds);
FtlcBlock* ftlc_func_add_block(FtlcFn* f);

/* SSA instructions */
FtlcInst* ftlc_emit_const(FtlcFn* f, FtlcBlock* b, uint8_t ty, int64_t val);
FtlcInst* ftlc_emit_fconst(FtlcFn* f, FtlcBlock* b, uint8_t ty, double val);
FtlcInst* ftlc_emit_arg(FtlcFn* f, FtlcBlock* b, uint8_t ty, int32_t index);
FtlcInst* ftlc_emit_alloca(FtlcFn* f, FtlcBlock* b, int64_t size, uint32_t align);
FtlcInst* ftlc_emit_entry_alloca(FtlcFn* f, int64_t size, uint32_t align);
FtlcInst* ftlc_emit_global_addr(FtlcFn* f, FtlcBlock* b, int32_t glob_idx);
FtlcInst* ftlc_emit_str_addr(FtlcFn* f, FtlcBlock* b, int32_t str_idx);
FtlcInst* ftlc_emit_load(FtlcFn* f, FtlcBlock* b, uint8_t ty, uint8_t mem_ty, int is_signed, FtlcInst* ptr, uint32_t align);
void ftlc_emit_store(FtlcFn* f, FtlcBlock* b, uint8_t mem_ty, FtlcInst* ptr, FtlcInst* val, uint32_t align);
FtlcInst* ftlc_emit_binop(FtlcFn* f, FtlcBlock* b, uint8_t binop, uint8_t ty, FtlcInst* lhs, FtlcInst* rhs);
FtlcInst* ftlc_emit_unop(FtlcFn* f, FtlcBlock* b, uint8_t unop, uint8_t ty, FtlcInst* x);
FtlcInst* ftlc_emit_fround(FtlcFn* f, FtlcBlock* b, uint8_t ty, int32_t mode, FtlcInst* x);
FtlcInst* ftlc_emit_ovf(FtlcFn* f, FtlcBlock* b, uint8_t ovf_kind, FtlcInst* lhs, FtlcInst* rhs);
FtlcInst* ftlc_emit_select(FtlcFn* f, FtlcBlock* b, uint8_t ty, FtlcInst* cond, FtlcInst* tval, FtlcInst* fval);
void ftlc_emit_memcopy(FtlcFn* f, FtlcBlock* b, FtlcInst* dst, FtlcInst* src, int64_t nbytes, uint32_t align);
FtlcInst* ftlc_emit_call(FtlcFn* f, FtlcBlock* b, FtlcFn* callee, uint8_t ret_ty, FtlcInst* const* args, size_t n_args);
FtlcInst* ftlc_emit_call_indirect(FtlcMod* m, FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* fn_ptr, FtlcInst* const* args, size_t n_args);
FtlcInst* ftlc_emit_call_indirect_stack(FtlcMod* m, FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* fn_ptr, FtlcInst* const* args, size_t n_args, uint64_t stack_mask);
FtlcInst* ftlc_emit_call_indirect_a64(FtlcMod* m, FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* fn_ptr, FtlcInst* const* args, size_t n_args, uint64_t stack_mask, uint64_t even_mask, int sret_x8);
FtlcInst* ftlc_emit_call_hi(FtlcFn* f, FtlcBlock* b, uint8_t hi_ty, FtlcInst* call_inst);
FtlcInst* ftlc_emit_call_ret_reg(FtlcFn* f, FtlcBlock* b, uint8_t ty, FtlcInst* call_inst, uint32_t reg_idx);
FtlcInst* ftlc_emit_gop(FtlcFn* f, FtlcBlock* b, int64_t enc, FtlcInst* x, FtlcInst* y);
FtlcInst* ftlc_emit_rdtsc(FtlcFn* f, FtlcBlock* b);
FtlcInst* ftlc_emit_phi(FtlcFn* f, FtlcBlock* b, uint8_t ty);
void ftlc_phi_add_incoming(FtlcInst* phi, FtlcInst* val);
FtlcInst* ftlc_emit_atomic(
    FtlcFn* f, FtlcBlock* b, uint8_t atomic_op, uint32_t size_bytes, uint8_t ret_ty,
    FtlcInst* ptr, FtlcInst* val, FtlcInst* expected
);
FtlcInst* ftlc_emit_syscall(
    FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* const* args, size_t n_args
);
FtlcInst* ftlc_emit_vbinop(
    FtlcFn* f, FtlcBlock* b, uint8_t binop, uint8_t vec_ty, uint8_t lane_ty, FtlcInst* lhs, FtlcInst* rhs
);
FtlcInst* ftlc_emit_vop(
    FtlcFn* f, FtlcBlock* b, uint8_t vec_ty, uint8_t lane_ty, int64_t enc, FtlcInst* const* ops, size_t n_ops
);
FtlcInst* ftlc_emit_vtoint(FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, int64_t kind, FtlcInst* vec);
FtlcInst* ftlc_emit_vsplat(FtlcFn* f, FtlcBlock* b, uint8_t vec_ty, uint8_t lane_ty, int64_t imm, FtlcInst* scalar);

/* Terminators */
void ftlc_emit_br(FtlcFn* f, FtlcBlock* b, FtlcBlock* target);
void ftlc_emit_condbr(FtlcFn* f, FtlcBlock* b, FtlcInst* cond, FtlcBlock* then_b, FtlcBlock* else_b);
void ftlc_emit_switch(
    FtlcFn* f, FtlcBlock* b, FtlcInst* scrut, FtlcBlock* default_b,
    const uint64_t* values, FtlcBlock* const* targets, size_t n_cases
);
void ftlc_emit_ret_void(FtlcFn* f, FtlcBlock* b);
void ftlc_emit_ret(FtlcFn* f, FtlcBlock* b, FtlcInst* val);
void ftlc_emit_ret2(FtlcFn* f, FtlcBlock* b, FtlcInst* lo, FtlcInst* hi);
void ftlc_emit_ret_multi(FtlcFn* f, FtlcBlock* b, FtlcInst* const* vals, size_t n);
void ftlc_emit_unreachable(FtlcFn* f, FtlcBlock* b);

/* Compile & extract raw object buffers */
int ftlc_mod_compile(FtlcMod* m, int opt_level, FtlcObjResult* out);
int ftlc_mod_compile_to_fd(FtlcMod* m, int opt_level, int fd);
void ftlc_obj_result_free(FtlcObjResult* res);

#ifdef __cplusplus
}
#endif
