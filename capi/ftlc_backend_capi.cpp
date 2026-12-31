#include "ftlc_backend_capi.h"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <memory>
#include <vector>

using namespace Ftl;
using namespace Ftl::IR;
using namespace Ftl::Backend;

struct FtlcMod {
    Module mod;
    Vec<IR::Function*> owned_funcs;
    UnorderedMap<uint64_t, IR::Function*> indirect_sentinels;
    UnorderedMap<String, IR::Function*> indirect_sentinels_a64;
    UnorderedMap<const IR::Function*, i32> func_addr_globals;
    UnorderedMap<const IR::Function*, uint8_t> func_export_kind;
    UnorderedMap<const IR::Function*, std::string> func_sections;
    UnorderedMap<const IR::Function*, uint8_t> func_used;
    UnorderedMap<int32_t, std::string> global_sections;
    UnorderedMap<int32_t, uint8_t> global_used;
    bool emit_debug_lines = false;
    bool emit_unwind_tables = false;
    std::string personality_sym;

    ~FtlcMod() {
        for (IR::Function* f : owned_funcs) {
            clear_eh_edges(*f);
            delete f;
        }
    }

    IR::Function* get_indirect_sentinel(uint64_t stack_mask = 0) {
        if (auto it = indirect_sentinels.find(stack_mask); it != indirect_sentinels.end())
            return it->second;
        auto* f = new IR::Function;
        if (stack_mask == 0) {
            f->name = "__ftlc_indirect_call";
        } else {
            char buf[48];
            std::snprintf(buf, sizeof(buf), "__ftlc_indirect_call_s%llx", (unsigned long long)stack_mask);
            f->name = buf;
            size_t max_bit = 0;
            for (size_t j = 0; j < 64; ++j) {
                if ((stack_mask >> j) & 1u) max_bit = j;
            }
            f->restrict_params.resize(max_bit + 2, 0);
            for (size_t j = 0; j <= max_bit; ++j) {
                if ((stack_mask >> j) & 1u) f->restrict_params[j + 1] |= 4;
            }
        }
        f->undefined = true;
        f->user_body = false;
        f->is_indirect_sentinel = true;
        f->writes_other = true;
        f->attrs = 0;
        owned_funcs.push_back(f);
        indirect_sentinels.emplace(stack_mask, f);
        return f;
    }

    IR::Function* get_indirect_sentinel_a64(uint64_t stack_mask, uint64_t even_mask, bool sret_x8) {
        if (even_mask == 0 && !sret_x8) return get_indirect_sentinel(stack_mask);
        char buf[96];
        std::snprintf(buf, sizeof(buf), "__ftlc_ind_a64_%llx_%llx_%d",
                      (unsigned long long)stack_mask, (unsigned long long)even_mask, sret_x8 ? 1 : 0);
        String key(buf);
        if (auto it = indirect_sentinels_a64.find(key); it != indirect_sentinels_a64.end())
            return it->second;
        auto* f = new IR::Function;
        f->name = key;
        size_t max_idx = sret_x8 ? 1 : 0;
        for (size_t j = 0; j < 64; ++j) {
            if (((stack_mask | even_mask) >> j) & 1u) max_idx = j + 1;
        }
        f->restrict_params.resize(max_idx + 1, 0);
        if (sret_x8) f->restrict_params[1] |= 8;
        for (size_t j = 0; j < 64; ++j) {
            if ((stack_mask >> j) & 1u) f->restrict_params[j + 1] |= 4;
            if ((even_mask >> j) & 1u) f->restrict_params[j + 1] |= 16;
        }
        f->undefined = true;
        f->user_body = false;
        f->is_indirect_sentinel = true;
        f->writes_other = true;
        f->attrs = 0;
        owned_funcs.push_back(f);
        indirect_sentinels_a64.emplace(std::move(key), f);
        return f;
    }
};

struct FtlcObjHandle {
    std::unique_ptr<Executable> exec;
    std::vector<uint8_t> code;
    std::vector<std::string> owned_names;
    std::vector<FtlcFuncSym> funcs;
    std::vector<FtlcGlobalSym> globals;
    std::vector<std::vector<FtlcGlobalReloc>> glob_relocs;
    std::vector<std::vector<uint8_t>> glob_data;
    std::vector<FtlcStringSym> strings;
    std::vector<std::string> str_data;
    std::vector<FtlcCodeReloc> relocs;
    std::vector<FtlcLineEntry> line_entries;
    std::vector<FtlcCfiRow> cfi_rows;
    std::vector<FtlcCfiSave> cfi_saves;
    std::vector<FtlcEhSite> eh_sites;
    std::string personality_sym;
};

static uint32_t g_capi_cur_loc = 0;

static inline void capi_stamp_loc(IR::Function* fn, Inst* i) {
    if (g_capi_cur_loc != 0) {
        if (fn->lines.size() <= usize(i->id)) fn->lines.resize(usize(i->id) + 1, 0);
        fn->lines[usize(i->id)] = g_capi_cur_loc;
    }
}

static inline void capi_append(IR::Function* fn, Block* blk, Inst* i) {
    capi_stamp_loc(fn, i);
    blk->append(i);
}

static Ty to_ty(uint8_t t) { return static_cast<Ty>(t); }

static Op to_binop(uint8_t op) {
    switch (op) {
        case FTLC_BIN_ADD: return Op::Add;
        case FTLC_BIN_SUB: return Op::Sub;
        case FTLC_BIN_MUL: return Op::Mul;
        case FTLC_BIN_SDIV: return Op::SDiv;
        case FTLC_BIN_UDIV: return Op::UDiv;
        case FTLC_BIN_SREM: return Op::SRem;
        case FTLC_BIN_UREM: return Op::URem;
        case FTLC_BIN_AND: return Op::And;
        case FTLC_BIN_OR: return Op::Or;
        case FTLC_BIN_XOR: return Op::Xor;
        case FTLC_BIN_SHL: return Op::Shl;
        case FTLC_BIN_SAR: return Op::Sar;
        case FTLC_BIN_SHR: return Op::Shr;
        case FTLC_BIN_MULHS: return Op::MulHS;
        case FTLC_BIN_MULHU: return Op::MulHU;
        case FTLC_BIN_ROTL: return Op::Rotl;
        case FTLC_BIN_EQ: return Op::Eq;
        case FTLC_BIN_NE: return Op::Ne;
        case FTLC_BIN_SLT: return Op::Slt;
        case FTLC_BIN_SLE: return Op::Sle;
        case FTLC_BIN_SGT: return Op::Sgt;
        case FTLC_BIN_SGE: return Op::Sge;
        case FTLC_BIN_ULT: return Op::Ult;
        case FTLC_BIN_ULE: return Op::Ule;
        case FTLC_BIN_UGT: return Op::Ugt;
        case FTLC_BIN_UGE: return Op::Uge;
        case FTLC_BIN_FADD: return Op::FAdd;
        case FTLC_BIN_FSUB: return Op::FSub;
        case FTLC_BIN_FMUL: return Op::FMul;
        case FTLC_BIN_FDIV: return Op::FDiv;
        case FTLC_BIN_FMIN: return Op::FMin;
        case FTLC_BIN_FMAX: return Op::FMax;
        case FTLC_BIN_FCOPYSIGN: return Op::FCopySign;
        case FTLC_BIN_FEQ: return Op::FEq;
        case FTLC_BIN_FNE: return Op::FNe;
        case FTLC_BIN_FLT: return Op::FLt;
        case FTLC_BIN_FLE: return Op::FLe;
        case FTLC_BIN_FGT: return Op::FGt;
        case FTLC_BIN_FGE: return Op::FGe;
        default: fatal("ftlc_capi: unknown binop {}", int(op));
    }
}

static Op to_unop(uint8_t op) {
    switch (op) {
        case FTLC_UN_NEG: return Op::Neg;
        case FTLC_UN_NOT: return Op::Not;
        case FTLC_UN_BSWAP: return Op::Bswap;
        case FTLC_UN_CLZ: return Op::Clz;
        case FTLC_UN_CTZ: return Op::Ctz;
        case FTLC_UN_POPCNT: return Op::Popcnt;
        case FTLC_UN_FNEG: return Op::FNeg;
        case FTLC_UN_FSQRT: return Op::FSqrt;
        case FTLC_UN_FABS: return Op::FAbs;
        case FTLC_UN_SEXT: return Op::SExt;
        case FTLC_UN_ZEXT: return Op::ZExt;
        case FTLC_UN_TRUNC: return Op::Trunc;
        case FTLC_UN_SITO_F: return Op::SIToF;
        case FTLC_UN_UITO_F: return Op::UIToF;
        case FTLC_UN_FTO_SI: return Op::FToSI;
        case FTLC_UN_FEXT: return Op::FExt;
        case FTLC_UN_FTRUNC: return Op::FTrunc;
        case FTLC_UN_BITCAST: return Op::Bitcast;
        default: fatal("ftlc_capi: unknown unop {}", int(op));
    }
}

extern "C" {

FtlcMod* ftlc_mod_new(void) {
    Ftl::set_jobs(1);
    auto* m = new FtlcMod;
    m->mod.object_mode = true;
    m->mod.reactor = true;
    m->mod.gnu_vectors = true;
    m->mod.main = nullptr;
#if defined(FTL_ARCH_A64)
    m->mod.popcnt = false;
    m->mod.avx2 = false;
    m->mod.fma = false;
    m->mod.isa = 0;
#else
    m->mod.popcnt = true;
    m->mod.avx2 = true;
    m->mod.fma = true;
    m->mod.isa = Sse2 | Sse3 | Ssse3 | Sse41 | Sse42 | Avx | Avx2 | Fma | Popcnt | Bmi | Bmi2 | Lzcnt | F16c | Movbe;
#endif
    return m;
}

void ftlc_mod_free(FtlcMod* m) { delete m; }

void ftlc_mod_set_isa(FtlcMod* m, int enable_avx2, int enable_fma, int enable_popcnt) {
#if defined(FTL_ARCH_A64)
    (void)m;
    (void)enable_avx2;
    (void)enable_fma;
    (void)enable_popcnt;
#else
    m->mod.avx2 = enable_avx2 != 0;
    m->mod.fma = enable_fma != 0;
    m->mod.popcnt = enable_popcnt != 0;
    u64 isa = Sse2 | Sse3 | Ssse3 | Sse41 | Sse42;
    if (enable_avx2) isa |= Avx | Avx2 | Bmi | Bmi2;
    if (enable_fma) isa |= Fma;
    if (enable_popcnt) isa |= Popcnt | Lzcnt;
    m->mod.isa = isa;
#endif
}

void ftlc_mod_set_a64_isa(FtlcMod* m, int enable_lse, int /*enable_crc*/, int /*enable_crypto*/, int is_macos) {
#if defined(FTL_ARCH_A64)
    m->mod.a64_lse = (is_macos != 0) || (enable_lse != 0);
#else
    (void)m;
    (void)enable_lse;
    (void)is_macos;
#endif
}

void ftlc_mod_set_debug_options(FtlcMod* m, int emit_debug_lines, int emit_unwind_tables, const char* personality_sym) {
    m->emit_debug_lines = emit_debug_lines != 0;
    m->emit_unwind_tables = emit_unwind_tables != 0;
    if (personality_sym && personality_sym[0] != '\0') {
        m->personality_sym = personality_sym;
    } else {
        m->personality_sym.clear();
    }
}

void ftlc_mod_dump_ir(FtlcMod* m) {
    IR::print(m->mod, stderr);
    std::fflush(stderr);
}

int32_t ftlc_mod_add_global(
    FtlcMod* m, const char* name, const uint8_t* data, uint32_t size, uint32_t align,
    int is_ro, int is_zero, int exported, int is_extern
) {
    Global g;
    g.name = name ? name : "";
    g.size = size;
    g.align = align ? align : 1;
    g.readonly = is_ro != 0;
    g.zero = is_zero != 0;
    g.exported = exported != 0;
    g.is_extern = is_extern != 0;
    if (!g.zero && !g.is_extern && size > 0) {
        g.data.resize(size, 0);
        if (data) std::memcpy(g.data.data(), data, size);
    }
    m->mod.globals.push_back(std::move(g));
    return i32(m->mod.globals.size() - 1);
}

int32_t ftlc_mod_add_tls_global(
    FtlcMod* m, const char* name, const uint8_t* data, uint32_t size, uint32_t align,
    int is_zero, int exported, int is_extern
) {
    Global g;
    g.name = name ? name : "";
    g.size = size;
    g.align = align ? align : 1;
    g.readonly = false;
    g.zero = is_zero != 0;
    g.tls = true;
    g.exported = exported != 0;
    g.is_extern = is_extern != 0;
    if (!g.zero && !g.is_extern && size > 0) {
        g.data.resize(size, 0);
        if (data) std::memcpy(g.data.data(), data, size);
    }
    m->mod.globals.push_back(std::move(g));
    return i32(m->mod.globals.size() - 1);
}

int32_t ftlc_mod_add_func_addr_global(FtlcMod* m, FtlcFn* target) {
    auto* fn = reinterpret_cast<IR::Function*>(target);
    if (auto it = m->func_addr_globals.find(fn); it != m->func_addr_globals.end())
        return it->second;
    Global g;
    g.name = "__fnref_" + fn->name;
    g.size = 8;
    g.align = 8;
    g.readonly = true;
    g.zero = true;
    g.func_target = fn;
    m->mod.globals.push_back(std::move(g));
    i32 idx = i32(m->mod.globals.size() - 1);
    m->func_addr_globals.emplace(fn, idx);
    return idx;
}

void ftlc_global_add_reloc_global(FtlcMod* m, int32_t glob_idx, uint32_t offset, int32_t target_glob, int64_t addend) {
    Global::Reloc r;
    r.offset = offset;
    r.string_index = -1;
    r.global_index = target_glob;
    r.addend = addend;
    r.func = nullptr;
    m->mod.globals[usize(glob_idx)].relocs.push_back(r);
}

void ftlc_global_add_reloc_func(FtlcMod* m, int32_t glob_idx, uint32_t offset, FtlcFn* target_fn, int64_t addend) {
    Global::Reloc r;
    r.offset = offset;
    r.string_index = -1;
    r.global_index = -1;
    r.addend = addend;
    r.func = reinterpret_cast<IR::Function*>(target_fn);
    m->mod.globals[usize(glob_idx)].relocs.push_back(r);
}

int32_t ftlc_mod_add_string(FtlcMod* m, const uint8_t* data, size_t len) {
    m->mod.strings.emplace_back(reinterpret_cast<const char*>(data), len);
    return i32(m->mod.strings.size() - 1);
}

FtlcFn* ftlc_mod_add_func(
    FtlcMod* m, const char* name, uint8_t ret_ty, const uint8_t* param_tys, size_t n_params,
    int exported, int is_extern
) {
    auto* f = new IR::Function;
    f->name = name ? name : "";
    f->ret_ty = to_ty(ret_ty);
    f->params.reserve(n_params);
    for (size_t k = 0; k < n_params; ++k) f->params.push_back(to_ty(param_tys[k]));
    f->user_body = is_extern <= 0;
    f->undefined = is_extern > 0;
    f->is_variadic = is_extern == 2 || is_extern == -1;
    if (is_extern > 0) {
        const String& n = f->name;
        if (n == "memcpy" || n == "memmove" || n == "memset" || n == "memcmp" || n == "bcmp"
            || n == "strlen" || n == "strcmp" || n == "strncmp" || n == "fma" || n == "fmaf") {
            f->is_runtime = true;
            f->is_variadic = false;
        } else if (n == "abort" || n == "exit" || n == "_exit" || n == "_Exit") {
            f->is_runtime = true;
            f->is_variadic = false;
            f->attrs |= FnAttr::NoReturn | FnAttr::Cold;
        }
    }
    if (!exported && is_extern <= 0) f->attrs |= FnAttr::Internal;
    if (is_extern <= 0 && exported >= 2) m->func_export_kind[f] = uint8_t(exported);
    m->owned_funcs.push_back(f);
    if (!is_extern) m->mod.funcs.push_back(f);
    return reinterpret_cast<FtlcFn*>(f);
}

void ftlc_func_set_inline_hint(FtlcFn* f, int always_inline, int no_inline) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    if (always_inline == 1) {
        fn->always_inline = true;
        fn->declared_inline = true;
    } else if (always_inline == 2) {
        fn->declared_inline = true;
        fn->weak_inline = true;
    }
    if (no_inline & 1) fn->attrs |= FnAttr::NoInline;
    if (no_inline & 2) fn->attrs |= FnAttr::Cold;
    if (no_inline & 4) fn->attrs |= FnAttr::NoReturn;
}

void ftlc_func_set_sret_size(FtlcFn* f, uint32_t sret_size) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    fn->sret_size = sret_size;
}

void ftlc_func_set_a64_sret(FtlcFn* f) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    if (fn->restrict_params.empty()) fn->restrict_params.resize(1, 0);
    fn->restrict_params[0] |= 8;
}

void ftlc_func_set_param_attrs(FtlcFn* f, int32_t param_idx, int is_restrict, uint32_t deref_bytes, int is_nonnull, int is_on_stack) {
    if (param_idx < 0) return;
    auto* fn = reinterpret_cast<IR::Function*>(f);
    size_t idx = size_t(param_idx);
    if (is_restrict || is_nonnull || is_on_stack) {
        if (fn->restrict_params.size() <= idx) fn->restrict_params.resize(idx + 1, 0);
        if (is_restrict) fn->restrict_params[idx] |= 1;
        if (is_nonnull) fn->restrict_params[idx] |= 2;
        if (is_on_stack) fn->restrict_params[idx] |= 4;
    }
    if (deref_bytes > 0) {
        if (fn->deref_params.size() <= idx) fn->deref_params.resize(idx + 1, 0);
        fn->deref_params[idx] = deref_bytes;
    }
}

void ftlc_func_set_param_align_even(FtlcFn* f, int32_t param_idx) {
    if (param_idx < 0) return;
    auto* fn = reinterpret_cast<IR::Function*>(f);
    size_t idx = size_t(param_idx);
    if (fn->restrict_params.size() <= idx) fn->restrict_params.resize(idx + 1, 0);
    fn->restrict_params[idx] |= 16;
}

void ftlc_func_set_link_section(FtlcMod* m, FtlcFn* f, const char* section, int is_used) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    if (section && section[0] != '\0') {
        m->func_sections[fn] = section;
    }
    if (is_used) {
        m->func_used[fn] = 1;
        fn->attrs &= ~FnAttr::Internal;
    }
}

void ftlc_global_set_link_section(FtlcMod* m, int32_t glob_idx, const char* section, int is_used) {
    if (glob_idx < 0 || size_t(glob_idx) >= m->mod.globals.size()) return;
    if (section && section[0] != '\0') {
        m->global_sections[glob_idx] = section;
    }
    if (is_used) {
        m->global_used[glob_idx] = 1;
        m->mod.globals[size_t(glob_idx)].exported = true;
    }
}

void ftlc_block_set_cold(FtlcBlock* b, int hard_cold) {
    auto* blk = reinterpret_cast<Block*>(b);
    if (hard_cold) {
        blk->cold = true;
    } else {
        blk->hint_cold = true;
    }
}

void ftlc_block_set_handler(FtlcBlock* b) {
    auto* blk = reinterpret_cast<Block*>(b);
    blk->in_handler = true;
    blk->cold = true;
}

void ftlc_func_set_decl_loc(FtlcFn* f, uint32_t loc_id) {
    reinterpret_cast<IR::Function*>(f)->decl_line = loc_id;
}

void ftlc_func_set_cur_loc(FtlcFn* /*f*/, uint32_t loc_id) {
    g_capi_cur_loc = loc_id;
}

void ftlc_func_add_eh_edge(FtlcFn* f, FtlcInst* call_inst, FtlcBlock* landing_bb, uint8_t kind) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    eh_edges_of(*fn, true)->push_back({reinterpret_cast<Inst*>(call_inst), reinterpret_cast<Block*>(landing_bb), kind});
}

FtlcInst* ftlc_emit_eh_edge_check(FtlcFn* f, FtlcBlock* b) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Syscall, Ty::I32);
    i->imm = asm_imm(AsmOp::EhEdgeCheck);
    i->boolean = true;
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_eh_exc_ptr(FtlcFn* f, FtlcBlock* b) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Syscall, Ty::I64);
    i->imm = asm_imm(AsmOp::EhExcPtr);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

void ftlc_inst_set_flags(FtlcInst* i, uint8_t tbaa, int nsw, int inbounds) {
    auto* inst = reinterpret_cast<Inst*>(i);
    if (tbaa) inst->tbaa = tbaa;
    if (nsw) inst->nsw = true;
    if (inbounds) inst->inbounds = true;
}

FtlcBlock* ftlc_func_add_block(FtlcFn* f) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    return reinterpret_cast<FtlcBlock*>(fn->new_block());
}

FtlcInst* ftlc_emit_const(FtlcFn* f, FtlcBlock* b, uint8_t ty, int64_t val) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Ty ft = to_ty(ty);
    if (ft == Ty::I8) val = i8(val);
    else if (ft == Ty::I16) val = i16(val);
    else if (ft == Ty::I32) val = i32(val);
    Inst* i = fn->new_inst(Op::Const, ft);
    i->imm = val;
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_fconst(FtlcFn* f, FtlcBlock* b, uint8_t ty, double val) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::FConst, to_ty(ty));
    i->fimm = val;
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_arg(FtlcFn* f, FtlcBlock* b, uint8_t ty, int32_t index) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Ty ft = to_ty(ty);
    if (ft == Ty::I8 || ft == Ty::I16) {
        Inst* raw = fn->new_inst(Op::Arg, Ty::I32);
        raw->imm = index;
        blk->append(raw);
        Inst* ext = fn->new_inst(ft == Ty::I8 ? Op::ZExt8 : Op::ZExt16, ft);
        ext->ops.push_back(raw);
        blk->append(ext);
        return reinterpret_cast<FtlcInst*>(ext);
    }
    Inst* i = fn->new_inst(Op::Arg, ft);
    i->imm = index;
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_alloca(FtlcFn* f, FtlcBlock* b, int64_t size, uint32_t align) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Alloca, Ty::I64);
    i->imm = size > 0 ? size : 1;
    i->set_align(align > 0 ? align : 1);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_entry_alloca(FtlcFn* f, int64_t size, uint32_t align) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    Block* entry = fn->blocks[0];
    Inst* i = fn->new_inst(Op::Alloca, Ty::I64);
    i->imm = size > 0 ? size : 1;
    i->set_align(align > 0 ? align : 1);
    entry->insert_at(0, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_global_addr(FtlcFn* f, FtlcBlock* b, int32_t glob_idx) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::GlobalAddr, Ty::I64);
    i->imm = glob_idx;
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_str_addr(FtlcFn* f, FtlcBlock* b, int32_t str_idx) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::StrAddr, Ty::I64);
    i->imm = str_idx;
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_load(FtlcFn* f, FtlcBlock* b, uint8_t ty, uint8_t mem_ty, int is_signed, FtlcInst* ptr, uint32_t align) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Ty ft = to_ty(ty);
    Inst* i = fn->new_inst(Op::Load, ft);
    i->mem = to_ty(mem_ty);
    i->mem_signed = (ft == Ty::I8 || ft == Ty::I16) ? false : (is_signed != 0);
    if (align > 0) i->set_align(align);
    i->ops.push_back(reinterpret_cast<Inst*>(ptr));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

void ftlc_emit_store(FtlcFn* f, FtlcBlock* b, uint8_t mem_ty, FtlcInst* ptr, FtlcInst* val, uint32_t align) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Store, Ty::None);
    i->mem = to_ty(mem_ty);
    if (align > 0) i->set_align(align);
    i->ops.push_back(reinterpret_cast<Inst*>(ptr));
    i->ops.push_back(reinterpret_cast<Inst*>(val));
    capi_append(fn, blk, i);
}

FtlcInst* ftlc_emit_binop(FtlcFn* f, FtlcBlock* b, uint8_t binop, uint8_t ty, FtlcInst* lhs, FtlcInst* rhs) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Op op = to_binop(binop);
    auto* l = reinterpret_cast<Inst*>(lhs);
    auto* r = reinterpret_cast<Inst*>(rhs);
#if defined(FTL_ARCH_A64)
    auto narrow_ext = [&](Inst* v, bool is_signed) -> Inst* {
        if (v->ty == Ty::I8 || v->ty == Ty::I16) {
            Op eop = (v->ty == Ty::I8) ? (is_signed ? Op::SExt8 : Op::ZExt8)
                                       : (is_signed ? Op::SExt16 : Op::ZExt16);
            Inst* ext = fn->new_inst(eop, Ty::I32);
            ext->ops.push_back(v);
            capi_append(fn, blk, ext);
            return ext;
        }
        return v;
    };
    if (op == Op::Rotl && (l->ty == Ty::I8 || l->ty == Ty::I16)) {
        int64_t bits = (l->ty == Ty::I8) ? 8 : 16;
        Inst* lx = narrow_ext(l, false);
        Inst* rx = narrow_ext(r, false);
        Inst* mask_c = fn->new_inst(Op::Const, Ty::I32);
        mask_c->imm = bits - 1;
        capi_append(fn, blk, mask_c);
        Inst* amt = fn->new_inst(Op::And, Ty::I32);
        amt->ops.push_back(rx);
        amt->ops.push_back(mask_c);
        capi_append(fn, blk, amt);
        Inst* bits_c = fn->new_inst(Op::Const, Ty::I32);
        bits_c->imm = bits;
        capi_append(fn, blk, bits_c);
        Inst* diff = fn->new_inst(Op::Sub, Ty::I32);
        diff->ops.push_back(bits_c);
        diff->ops.push_back(amt);
        capi_append(fn, blk, diff);
        Inst* ramt = fn->new_inst(Op::And, Ty::I32);
        ramt->ops.push_back(diff);
        ramt->ops.push_back(mask_c);
        capi_append(fn, blk, ramt);
        Inst* hi = fn->new_inst(Op::Shl, Ty::I32);
        hi->ops.push_back(lx);
        hi->ops.push_back(amt);
        capi_append(fn, blk, hi);
        Inst* lo = fn->new_inst(Op::Shr, Ty::I32);
        lo->ops.push_back(lx);
        lo->ops.push_back(ramt);
        capi_append(fn, blk, lo);
        Inst* comb = fn->new_inst(Op::Or, Ty::I32);
        comb->ops.push_back(hi);
        comb->ops.push_back(lo);
        capi_append(fn, blk, comb);
        Inst* res = fn->new_inst(bits == 8 ? Op::ZExt8 : Op::ZExt16, to_ty(ty));
        res->ops.push_back(comb);
        capi_append(fn, blk, res);
        return reinterpret_cast<FtlcInst*>(res);
    }
    if (op == Op::Sar) {
        l = narrow_ext(l, true);
        r = narrow_ext(r, false);
    } else if (op == Op::Shl || op == Op::Shr) {
        if (op == Op::Shr) l = narrow_ext(l, false);
        r = narrow_ext(r, false);
    } else {
        bool need_sext = (op == Op::Slt || op == Op::Sle || op == Op::Sgt || op == Op::Sge
                          || op == Op::SDiv || op == Op::SRem);
        bool need_zext = (op == Op::Eq || op == Op::Ne
                          || op == Op::Ult || op == Op::Ule || op == Op::Ugt || op == Op::Uge
                          || op == Op::UDiv || op == Op::URem || op == Op::Rotl);
        if (need_sext) {
            l = narrow_ext(l, true);
            r = narrow_ext(r, true);
        } else if (need_zext) {
            l = narrow_ext(l, false);
            r = narrow_ext(r, false);
        }
    }
#endif
    Inst* i = fn->new_inst(op, to_ty(ty));
    if (is_compare(op)) i->boolean = true;
    i->ops.push_back(l);
    i->ops.push_back(r);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_unop(FtlcFn* f, FtlcBlock* b, uint8_t unop, uint8_t ty, FtlcInst* x) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* src = reinterpret_cast<Inst*>(x);
    Ty dst_ty = to_ty(ty);
    Op op = to_unop(unop);
    if (op == Op::SExt) {
        if (src->ty == Ty::I8) op = Op::SExt8;
        else if (src->ty == Ty::I16) op = Op::SExt16;
    } else if (op == Op::ZExt) {
        if (src->ty == Ty::I8) op = Op::ZExt8;
        else if (src->ty == Ty::I16) op = Op::ZExt16;
    } else if (op == Op::Trunc) {
        if (dst_ty == Ty::I8) op = Op::ZExt8;
        else if (dst_ty == Ty::I16) op = Op::ZExt16;
    }
#if defined(FTL_ARCH_A64)
    if (src->ty == Ty::I8 || src->ty == Ty::I16) {
        int64_t bits = (src->ty == Ty::I8) ? 8 : 16;
        if (op == Op::Bswap) {
            if (bits == 8) {
                Inst* res = fn->new_inst(Op::ZExt8, dst_ty);
                res->ops.push_back(src);
                capi_append(fn, blk, res);
                return reinterpret_cast<FtlcInst*>(res);
            }
            Inst* ext = fn->new_inst(Op::ZExt16, Ty::I32);
            ext->ops.push_back(src);
            capi_append(fn, blk, ext);
            Inst* bs = fn->new_inst(Op::Bswap, Ty::I32);
            bs->ops.push_back(ext);
            capi_append(fn, blk, bs);
            Inst* sh = fn->new_inst(Op::Const, Ty::I32);
            sh->imm = 16;
            capi_append(fn, blk, sh);
            Inst* res = fn->new_inst(Op::Shr, dst_ty);
            res->ops.push_back(bs);
            res->ops.push_back(sh);
            capi_append(fn, blk, res);
            return reinterpret_cast<FtlcInst*>(res);
        }
        if (op == Op::Clz) {
            Inst* ext = fn->new_inst(bits == 8 ? Op::ZExt8 : Op::ZExt16, Ty::I32);
            ext->ops.push_back(src);
            capi_append(fn, blk, ext);
            Inst* cz = fn->new_inst(Op::Clz, Ty::I32);
            cz->ops.push_back(ext);
            capi_append(fn, blk, cz);
            Inst* adj = fn->new_inst(Op::Const, Ty::I32);
            adj->imm = 32 - bits;
            capi_append(fn, blk, adj);
            Inst* res = fn->new_inst(Op::Sub, dst_ty);
            res->ops.push_back(cz);
            res->ops.push_back(adj);
            capi_append(fn, blk, res);
            return reinterpret_cast<FtlcInst*>(res);
        }
        if (op == Op::Ctz) {
            Inst* ext = fn->new_inst(bits == 8 ? Op::ZExt8 : Op::ZExt16, Ty::I32);
            ext->ops.push_back(src);
            capi_append(fn, blk, ext);
            Inst* sent = fn->new_inst(Op::Const, Ty::I32);
            sent->imm = (1LL << bits);
            capi_append(fn, blk, sent);
            Inst* orv = fn->new_inst(Op::Or, Ty::I32);
            orv->ops.push_back(ext);
            orv->ops.push_back(sent);
            capi_append(fn, blk, orv);
            Inst* res = fn->new_inst(Op::Ctz, dst_ty);
            res->ops.push_back(orv);
            capi_append(fn, blk, res);
            return reinterpret_cast<FtlcInst*>(res);
        }
        if (op == Op::SIToF || op == Op::UIToF || op == Op::Popcnt) {
            bool is_signed = (op == Op::SIToF);
            Op eop = (src->ty == Ty::I8) ? (is_signed ? Op::SExt8 : Op::ZExt8)
                                         : (is_signed ? Op::SExt16 : Op::ZExt16);
            Inst* ext = fn->new_inst(eop, Ty::I32);
            ext->ops.push_back(src);
            capi_append(fn, blk, ext);
            src = ext;
        }
    }
#endif
    Inst* i = fn->new_inst(op, dst_ty);
    i->ops.push_back(src);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_fround(FtlcFn* f, FtlcBlock* b, uint8_t ty, int32_t mode, FtlcInst* x) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::FRound, to_ty(ty));
    i->imm = i64(mode);
    i->ops.push_back(reinterpret_cast<Inst*>(x));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_ovf(FtlcFn* f, FtlcBlock* b, uint8_t ovf_kind, FtlcInst* lhs, FtlcInst* rhs) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Ovf, Ty::I32);
    i->imm = i64(ovf_kind);
    i->boolean = true;
    i->ops.push_back(reinterpret_cast<Inst*>(lhs));
    i->ops.push_back(reinterpret_cast<Inst*>(rhs));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_select(FtlcFn* f, FtlcBlock* b, uint8_t ty, FtlcInst* cond, FtlcInst* tval, FtlcInst* fval) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* cv = reinterpret_cast<Inst*>(cond);
#if defined(FTL_ARCH_A64)
    if (cv->ty == Ty::I8 || cv->ty == Ty::I16) {
        Inst* ext = fn->new_inst(cv->ty == Ty::I8 ? Op::ZExt8 : Op::ZExt16, Ty::I32);
        ext->ops.push_back(cv);
        capi_append(fn, blk, ext);
        cv = ext;
    }
#endif
    Inst* i = fn->new_inst(Op::Select, to_ty(ty));
    i->ops.push_back(cv);
    i->ops.push_back(reinterpret_cast<Inst*>(tval));
    i->ops.push_back(reinterpret_cast<Inst*>(fval));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

void ftlc_emit_memcopy(FtlcFn* f, FtlcBlock* b, FtlcInst* dst, FtlcInst* src, int64_t nbytes, uint32_t align) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::MemCopy, Ty::None);
    i->imm = nbytes;
    // FTLC's ir/memory.cpp maps MemCopy align==64 -> Ty::V512 (AVX-512 vmovdqu64)
    // and align>=128 -> mismatched copy stride. Clamp to <= 16 on AArch64 (NEON) or <= 32 on x86-64 (AVX2).
#if defined(FTL_ARCH_A64)
    if (align > 16) align = 16;
#else
    if (align > 32) align = 32;
#endif
    if (align > 0) i->set_align(align);
    i->ops.push_back(reinterpret_cast<Inst*>(dst));
    i->ops.push_back(reinterpret_cast<Inst*>(src));
    capi_append(fn, blk, i);
}

FtlcInst* ftlc_emit_call(FtlcFn* f, FtlcBlock* b, FtlcFn* callee, uint8_t ret_ty, FtlcInst* const* args, size_t n_args) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Call, to_ty(ret_ty));
    i->callee = reinterpret_cast<IR::Function*>(callee);
    for (size_t k = 0; k < n_args; ++k) i->ops.push_back(reinterpret_cast<Inst*>(args[k]));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_call_indirect_stack(FtlcMod* m, FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* fn_ptr, FtlcInst* const* args, size_t n_args, uint64_t stack_mask) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Call, to_ty(ret_ty));
    i->callee = m->get_indirect_sentinel(stack_mask);
    i->ops.push_back(reinterpret_cast<Inst*>(fn_ptr));
    for (size_t k = 0; k < n_args; ++k) i->ops.push_back(reinterpret_cast<Inst*>(args[k]));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_call_indirect_a64(FtlcMod* m, FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* fn_ptr, FtlcInst* const* args, size_t n_args, uint64_t stack_mask, uint64_t even_mask, int sret_x8) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Call, to_ty(ret_ty));
    i->callee = m->get_indirect_sentinel_a64(stack_mask, even_mask, sret_x8 != 0);
    i->ops.push_back(reinterpret_cast<Inst*>(fn_ptr));
    for (size_t k = 0; k < n_args; ++k) i->ops.push_back(reinterpret_cast<Inst*>(args[k]));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_call_indirect(FtlcMod* m, FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* fn_ptr, FtlcInst* const* args, size_t n_args) {
    return ftlc_emit_call_indirect_stack(m, f, b, ret_ty, fn_ptr, args, n_args, 0);
}

FtlcInst* ftlc_emit_gop(FtlcFn* f, FtlcBlock* b, int64_t enc, FtlcInst* x, FtlcInst* y) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::GOp, Ty::I64);
    i->imm = enc;
    i->ops.push_back(reinterpret_cast<Inst*>(x));
    i->ops.push_back(reinterpret_cast<Inst*>(y));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_rdtsc(FtlcFn* f, FtlcBlock* b) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Syscall, Ty::I64);
    i->imm = asm_imm(AsmOp::Rdtsc);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_call_hi(FtlcFn* f, FtlcBlock* b, uint8_t hi_ty, FtlcInst* call_inst) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* ci = reinterpret_cast<Inst*>(call_inst);
    fn->has_call_hi = true;
    Inst* i = fn->new_inst(Op::CallHi, to_ty(hi_ty));
    i->ops.push_back(ci);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_call_ret_reg(FtlcFn* f, FtlcBlock* b, uint8_t ty, FtlcInst* call_inst, uint32_t reg_idx) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* ci = reinterpret_cast<Inst*>(call_inst);
    fn->has_call_hi = true;
    Inst* i = fn->new_inst(Op::CallHi, to_ty(ty));
    i->imm = (reg_idx == 0) ? -1 : i64(reg_idx);
    i->ops.push_back(ci);
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_vbinop(
    FtlcFn* f, FtlcBlock* b, uint8_t binop, uint8_t vec_ty, uint8_t lane_ty, FtlcInst* lhs, FtlcInst* rhs
) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Op op = (binop == 255) ? Op::VSad : to_binop(binop);
    Inst* i = fn->new_inst(op, to_ty(vec_ty));
    i->mem = to_ty(lane_ty);
    i->ops.push_back(reinterpret_cast<Inst*>(lhs));
    i->ops.push_back(reinterpret_cast<Inst*>(rhs));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_vop(
    FtlcFn* f, FtlcBlock* b, uint8_t vec_ty, uint8_t lane_ty, int64_t enc, FtlcInst* const* ops, size_t n_ops
) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::VOp, to_ty(vec_ty));
    i->mem = to_ty(lane_ty);
    i->imm = enc;
    for (size_t k = 0; k < n_ops; ++k) i->ops.push_back(reinterpret_cast<Inst*>(ops[k]));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_vtoint(FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, int64_t kind, FtlcInst* vec) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::VToInt, to_ty(ret_ty));
    i->imm = kind;
    i->ops.push_back(reinterpret_cast<Inst*>(vec));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_vsplat(FtlcFn* f, FtlcBlock* b, uint8_t vec_ty, uint8_t lane_ty, int64_t imm, FtlcInst* scalar) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Splat, to_ty(vec_ty));
    i->mem = to_ty(lane_ty);
    i->imm = imm;
    i->ops.push_back(reinterpret_cast<Inst*>(scalar));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_phi(FtlcFn* f, FtlcBlock* b, uint8_t ty) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Phi, to_ty(ty));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

void ftlc_phi_add_incoming(FtlcInst* phi, FtlcInst* val) {
    reinterpret_cast<Inst*>(phi)->ops.push_back(reinterpret_cast<Inst*>(val));
}

FtlcInst* ftlc_emit_atomic(
    FtlcFn* f, FtlcBlock* b, uint8_t atomic_op, uint32_t size_bytes, uint8_t ret_ty,
    FtlcInst* ptr, FtlcInst* val, FtlcInst* expected
) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    if (atomic_op == FTLC_ATOMIC_CAS16) {
        Inst* z = fn->new_inst(Op::Const, Ty::I64);
        z->imm = 0;
        blk->append(z);
        Inst* i = fn->new_inst(Op::Syscall, to_ty(ret_ty));
        i->imm = asm_imm(AsmOp::AtomicCas16, 16);
        i->ops.push_back(z);
        i->ops.push_back(reinterpret_cast<Inst*>(ptr));
        i->ops.push_back(reinterpret_cast<Inst*>(expected));
        i->ops.push_back(reinterpret_cast<Inst*>(val));
        blk->append(i);
        return reinterpret_cast<FtlcInst*>(i);
    }
    AsmOp kind;
    switch (atomic_op) {
        case FTLC_ATOMIC_LOAD:  kind = AsmOp::AtomicLoad; break;
        case FTLC_ATOMIC_STORE: kind = AsmOp::AtomicXchg; break; // x86-64 SeqCst store via XCHG
        case FTLC_ATOMIC_STORE_RELEASE: kind = AsmOp::AtomicStore; break; // x86-64 TSO Release/Relaxed mov
        case FTLC_ATOMIC_XCHG:  kind = AsmOp::AtomicXchg; break;
        case FTLC_ATOMIC_XADD:  kind = AsmOp::AtomicXadd; break;
        case FTLC_ATOMIC_AND:   kind = AsmOp::AtomicAnd;  break;
        case FTLC_ATOMIC_OR:    kind = AsmOp::AtomicOr;   break;
        case FTLC_ATOMIC_XOR:   kind = AsmOp::AtomicXor;  break;
        case FTLC_ATOMIC_NAND:  kind = AsmOp::AtomicNand; break;
        case FTLC_ATOMIC_CAS:   kind = AsmOp::AtomicCas;  break;
        case FTLC_ATOMIC_FENCE: kind = AsmOp::Mfence;     break;
        case FTLC_ATOMIC_PAUSE: kind = AsmOp::Pause;      break;
        default: fatal("ftlc_capi: unknown atomic_op {}", int(atomic_op));
    }
    Inst* rax_op = expected ? reinterpret_cast<Inst*>(expected) : fn->new_inst(Op::Const, Ty::I64);
    if (!expected) {
        rax_op->imm = 0;
        blk->append(rax_op);
    }
    Inst* i = fn->new_inst(Op::Syscall, to_ty(ret_ty));
    i->imm = asm_imm(kind, i64(size_bytes));
    i->ops.push_back(rax_op);
    if (ptr) i->ops.push_back(reinterpret_cast<Inst*>(ptr));
    if (val) i->ops.push_back(reinterpret_cast<Inst*>(val));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

FtlcInst* ftlc_emit_syscall(
    FtlcFn* f, FtlcBlock* b, uint8_t ret_ty, FtlcInst* const* args, size_t n_args
) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Syscall, to_ty(ret_ty));
    i->imm = asm_imm(AsmOp::Syscall, 0);
    for (size_t k = 0; k < n_args; ++k) i->ops.push_back(reinterpret_cast<Inst*>(args[k]));
    capi_append(fn, blk, i);
    return reinterpret_cast<FtlcInst*>(i);
}

void ftlc_emit_br(FtlcFn* f, FtlcBlock* b, FtlcBlock* target) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* tgt = reinterpret_cast<Block*>(target);
    Inst* i = fn->new_inst(Op::Br, Ty::None);
    capi_append(fn, blk, i);
    blk->succs = {tgt};
}

void ftlc_emit_condbr(FtlcFn* f, FtlcBlock* b, FtlcInst* cond, FtlcBlock* then_b, FtlcBlock* else_b) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* cv = reinterpret_cast<Inst*>(cond);
#if defined(FTL_ARCH_A64)
    if (cv->ty == Ty::I8 || cv->ty == Ty::I16) {
        Inst* ext = fn->new_inst(cv->ty == Ty::I8 ? Op::ZExt8 : Op::ZExt16, Ty::I32);
        ext->ops.push_back(cv);
        capi_append(fn, blk, ext);
        cv = ext;
    }
#endif
    Inst* i = fn->new_inst(Op::CondBr, Ty::None);
    i->ops.push_back(cv);
    capi_append(fn, blk, i);
    blk->succs = {reinterpret_cast<Block*>(then_b), reinterpret_cast<Block*>(else_b)};
}

void ftlc_emit_switch(
    FtlcFn* f, FtlcBlock* b, FtlcInst* scrut, FtlcBlock* default_b,
    const uint64_t* values, FtlcBlock* const* targets, size_t n_cases
) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    auto* sv = reinterpret_cast<Inst*>(scrut);
#if defined(FTL_ARCH_A64)
    if (sv->ty == Ty::I8 || sv->ty == Ty::I16) {
        Inst* ext = fn->new_inst(sv->ty == Ty::I8 ? Op::ZExt8 : Op::ZExt16, Ty::I32);
        ext->ops.push_back(sv);
        capi_append(fn, blk, ext);
        sv = ext;
    }
#endif
    Inst* i = fn->new_inst(Op::Switch, Ty::None);
    i->ops.push_back(sv);

    BlockList succs;
    succs.push_back(reinterpret_cast<Block*>(default_b));
    struct PairCase { uint64_t v; u32 succ; };
    std::vector<PairCase> cases;
    cases.reserve(n_cases);
    for (size_t k = 0; k < n_cases; ++k) {
        Block* t = reinterpret_cast<Block*>(targets[k]);
        u32 idx = 0;
        bool found = false;
        for (u32 j = 0; j < succs.size(); ++j) {
            if (succs[j] == t) { idx = j; found = true; break; }
        }
        if (!found) {
            idx = u32(succs.size());
            succs.push_back(t);
        }
        if (idx != 0) cases.push_back({values[k], idx});
    }
    std::sort(cases.begin(), cases.end(), [](const PairCase& a, const PairCase& b) { return a.v < b.v; });

    u32 begin = u32(fn->switch_cases.size());
    for (const auto& c : cases) {
        if (!fn->switch_cases.empty() && fn->switch_cases.size() > begin
            && fn->switch_cases.back().succ == c.succ && fn->switch_cases.back().hi + 1 == c.v) {
            fn->switch_cases.back().hi = c.v;
        } else {
            fn->switch_cases.push_back({c.v, c.v, c.succ});
        }
    }
    u32 end = u32(fn->switch_cases.size());
    i->imm = i64(fn->switches.size());
    fn->switches.push_back({begin, end});
    capi_append(fn, blk, i);
    blk->succs = succs;
}

void ftlc_emit_ret_void(FtlcFn* f, FtlcBlock* b) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Ret, Ty::None);
    capi_append(fn, blk, i);
}

void ftlc_emit_ret(FtlcFn* f, FtlcBlock* b, FtlcInst* val) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Ret, Ty::None);
    i->ops.push_back(reinterpret_cast<Inst*>(val));
    capi_append(fn, blk, i);
}

void ftlc_emit_ret2(FtlcFn* f, FtlcBlock* b, FtlcInst* lo, FtlcInst* hi) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Ret, Ty::None);
    i->ops.push_back(reinterpret_cast<Inst*>(lo));
    i->ops.push_back(reinterpret_cast<Inst*>(hi));
    capi_append(fn, blk, i);
}

void ftlc_emit_ret_multi(FtlcFn* f, FtlcBlock* b, FtlcInst* const* vals, size_t n) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Ret, Ty::None);
    for (size_t k = 0; k < n; ++k) i->ops.push_back(reinterpret_cast<Inst*>(vals[k]));
    capi_append(fn, blk, i);
}

void ftlc_emit_unreachable(FtlcFn* f, FtlcBlock* b) {
    auto* fn = reinterpret_cast<IR::Function*>(f);
    auto* blk = reinterpret_cast<Block*>(b);
    Inst* i = fn->new_inst(Op::Unreachable, Ty::None);
    capi_append(fn, blk, i);
}

static void devirtualize_const_fn_calls(Module& mod) {
    for (IR::Function* f : mod.funcs) {
        if (!f || f->blocks.empty()) continue;
        // Collect allocas that have a single unambiguous Store (no address escape)
        UnorderedMap<const Inst*, Inst*> unique_store;
        UnorderedMap<const Inst*, bool> bad_alloca;
        for (Block* b : f->blocks) {
            for (Inst* i : b->insts) {
                if (i->op == Op::Store && i->ops.size() == 2 && i->ops[0]->op == Op::Alloca) {
                    const Inst* slot = i->ops[0];
                    if (unique_store.find(slot) != unique_store.end()) {
                        bad_alloca[slot] = true;
                    } else {
                        unique_store[slot] = i->ops[1];
                    }
                } else {
                    for (size_t k = 0; k < i->ops.size(); ++k) {
                        const Inst* op = i->ops[k];
                        if (op && op->op == Op::Alloca && !(i->op == Op::Load && k == 0)) {
                            bad_alloca[op] = true;
                        }
                    }
                }
            }
        }
        auto resolve_fn = [&](Inst* fp) -> IR::Function* {
            for (int step = 0; step < 6 && fp; ++step) {
                if (fp->op == Op::Copy || fp->op == Op::Bitcast) {
                    fp = fp->ops.empty() ? nullptr : fp->ops[0];
                } else if (fp->op == Op::Load && !fp->ops.empty() && fp->ops[0]->op == Op::Alloca) {
                    const Inst* slot = fp->ops[0];
                    if (bad_alloca.find(slot) != bad_alloca.end()) return nullptr;
                    auto it = unique_store.find(slot);
                    if (it == unique_store.end()) return nullptr;
                    fp = it->second;
                } else {
                    break;
                }
            }
            if (!fp || fp->op != Op::GlobalAddr || fp->imm < 0) return nullptr;
            size_t gidx = size_t(fp->imm);
            if (gidx >= mod.globals.size()) return nullptr;
            return mod.globals[gidx].func_target;
        };
        for (Block* b : f->blocks) {
            for (Inst* i : b->insts) {
                if (i->op != Op::Call || !i->callee || !i->callee->is_indirect_sentinel || i->ops.empty())
                    continue;
                if (!i->callee->restrict_params.empty()) continue;
                IR::Function* target = resolve_fn(i->ops[0]);
                if (!target) continue;
                i->callee = target;
                i->ops.erase(i->ops.begin());
            }
        }
    }
}

int ftlc_mod_compile(FtlcMod* m, int opt_level, FtlcObjResult* out) {
    // Keep FTLC's internal worker pool single-threaded inside the self-hosted `0 %fs:` shared library.
    Ftl::set_jobs(1);
    std::memset(out, 0, sizeof(*out));
    auto* h = new FtlcObjHandle;

    devirtualize_const_fn_calls(m->mod);

    // Rebuild CFG predecessors from successors and compute RPO before optimization
    for (IR::Function* f : m->mod.funcs) {
        if (f->blocks.empty()) continue;
        for (Block* b : f->blocks) b->preds.clear();
        for (Block* b : f->blocks)
            for (Block* s : b->succs) s->preds.push_back(b);
        f->cfg_changed();
        compute_rpo(*f);
    }

    CodegenOptions opts;
    opts.optimize = opt_level > 0;
    opts.pie = true;
    opts.isa = m->mod.isa;
    opts.cxx = false;
    opts.debug = m->emit_debug_lines;
    opts.unwind_tables = m->emit_unwind_tables;
    opts.symbols = false;

    h->exec = std::make_unique<Executable>(opts);
    IR::optimize(m->mod, opt_level, h->exec.get());
    const LinkImage& link = h->exec->finish_image();

    h->code.assign(link.code, link.code + link.code_size);
    h->personality_sym = m->personality_sym;

    UnorderedMap<const IR::Function*, const FuncDebug*> dbg_by_fn;
    for (const FuncDebug& d : link.funcs) {
        if (d.func) dbg_by_fn.emplace(d.func, &d);
    }

    // Map defined Function* -> index in h->funcs from exact LinkImage::func_spans (preserves ICF twins & entry offsets)
    UnorderedMap<const IR::Function*, i32> fn_index;
    auto export_kind_of = [&](const IR::Function* f) -> uint8_t {
        if (f->attrs & FnAttr::Internal) return 0;
        auto it = m->func_export_kind.find(f);
        return (it != m->func_export_kind.end()) ? it->second : 1;
    };
    std::vector<size_t> func_sec_idx;
    if (!link.func_spans.empty()) {
        h->funcs.reserve(link.func_spans.size());
        func_sec_idx.reserve(link.func_spans.size());
        for (const auto& sp : link.func_spans) {
            i32 idx = i32(h->funcs.size());
            fn_index.emplace(sp.func, idx);
            h->owned_names.push_back(sp.func->name);
            size_t sec_i = size_t(-1);
            if (auto sit = m->func_sections.find(sp.func); sit != m->func_sections.end()) {
                sec_i = h->owned_names.size();
                h->owned_names.push_back(sit->second);
            }
            func_sec_idx.push_back(sec_i);
            uint8_t used = 0;
            if (auto uit = m->func_used.find(sp.func); uit != m->func_used.end()) used = uit->second;
            FtlcFuncSym fs{};
            fs.name = nullptr; // patched after vector is finalized
            fs.link_section = nullptr;
            fs.offset = uint64_t(sp.func->text_pos);
            fs.size = sp.folded_into ? 0 : uint64_t(sp.span_size);
            fs.span_offset = sp.folded_into ? 0 : uint64_t(sp.span_start);
            fs.entry_offset = sp.folded_into ? 0 : sp.entry_offset;
            fs.align = sp.align ? sp.align : 16;
            fs.fold_target = -1;
            fs.exported = export_kind_of(sp.func);
            fs.is_used = used;
            fs.decl_loc = sp.func->decl_line;
            if (!sp.folded_into) {
                if (auto dit = dbg_by_fn.find(sp.func); dit != dbg_by_fn.end()) {
                    const FuncDebug* d = dit->second;
                    u32 sp_start = sp.span_start;
                    u32 sp_end = sp.span_start + sp.span_size;
                    fs.lines_start = uint32_t(h->line_entries.size());
                    for (const auto& l : d->lines) {
                        if (l.first >= sp_start && l.first < sp_end && l.second != 0) {
                            h->line_entries.push_back({l.first - sp_start, l.second});
                        }
                    }
                    fs.n_lines = uint32_t(h->line_entries.size()) - fs.lines_start;
                    fs.has_cfi = d->has_cfi ? 1 : 0;
                    fs.cfi_start = uint32_t(h->cfi_rows.size());
                    for (const CfiRow& r : d->cfi) {
                        if (r.at >= sp_start && r.at <= sp_end) {
                            h->cfi_rows.push_back({r.at - sp_start, r.cfa_off, r.cfa_reg, r.saved});
                        }
                    }
                    fs.n_cfi = uint32_t(h->cfi_rows.size()) - fs.cfi_start;
                    fs.saves_start = uint32_t(h->cfi_saves.size());
                    for (const auto& sv : d->saves) {
                        h->cfi_saves.push_back({sv.first, sv.second});
                    }
                    fs.n_saves = uint32_t(h->cfi_saves.size()) - fs.saves_start;
                    fs.eh_start = uint32_t(h->eh_sites.size());
                    for (const auto& es : d->eh_sites) {
                        if (es.call_start >= sp_start && es.call_end <= sp_end && es.lp_offset >= sp_start && es.lp_offset < sp_end) {
                            h->eh_sites.push_back({es.call_start - sp_start, es.call_end - sp_start, es.lp_offset - sp_start, es.kind});
                        }
                    }
                    fs.n_eh = uint32_t(h->eh_sites.size()) - fs.eh_start;
                }
            }
            h->funcs.push_back(fs);
        }
        for (size_t k = 0; k < link.func_spans.size(); ++k) {
            const auto& sp = link.func_spans[k];
            if (sp.folded_into) {
                auto it = fn_index.find(sp.folded_into);
                if (it != fn_index.end()) {
                    h->funcs[k].fold_target = it->second;
                    h->funcs[k].entry_offset = h->funcs[size_t(it->second)].entry_offset;
                }
            }
        }
    } else {
        h->funcs.reserve(m->mod.funcs.size());
        func_sec_idx.reserve(m->mod.funcs.size());
        for (IR::Function* f : m->mod.funcs) {
            if (f->text_pos < 0) continue;
            i32 idx = i32(h->funcs.size());
            fn_index.emplace(f, idx);
            h->owned_names.push_back(f->name);
            size_t sec_i = size_t(-1);
            if (auto sit = m->func_sections.find(f); sit != m->func_sections.end()) {
                sec_i = h->owned_names.size();
                h->owned_names.push_back(sit->second);
            }
            func_sec_idx.push_back(sec_i);
            uint8_t used = 0;
            if (auto uit = m->func_used.find(f); uit != m->func_used.end()) used = uit->second;
            FtlcFuncSym fs{};
            fs.name = nullptr;
            fs.link_section = nullptr;
            fs.offset = uint64_t(f->text_pos);
            fs.size = 0;
            fs.span_offset = uint64_t(f->text_pos);
            fs.entry_offset = 0;
            fs.align = 16;
            fs.fold_target = -1;
            fs.exported = export_kind_of(f);
            fs.is_used = used;
            h->funcs.push_back(fs);
        }
        if (!h->funcs.empty()) {
            std::vector<size_t> order(h->funcs.size());
            for (size_t k = 0; k < order.size(); ++k) order[k] = k;
            std::sort(order.begin(), order.end(), [&](size_t a, size_t b) {
                return h->funcs[a].offset < h->funcs[b].offset;
            });
            for (size_t k = 0; k < order.size(); ++k) {
                uint64_t start = h->funcs[order[k]].offset;
                uint64_t end = (k + 1 < order.size()) ? h->funcs[order[k + 1]].offset : h->code.size();
                h->funcs[order[k]].size = end >= start ? end - start : 0;
            }
        }
    }

    std::vector<size_t> func_name_idx;
    func_name_idx.reserve(h->funcs.size());
    size_t cur_fn_name = 0;
    for (size_t i = 0; i < h->funcs.size(); ++i) {
        func_name_idx.push_back(cur_fn_name++);
        if (func_sec_idx[i] != size_t(-1)) ++cur_fn_name;
    }

    // Globals (includes constant pool globals added by Image::append)
    size_t n_globs = m->mod.globals.size();
    h->globals.resize(n_globs);
    h->glob_relocs.resize(n_globs);
    h->glob_data.resize(n_globs);
    std::vector<size_t> glob_name_idx(n_globs);
    std::vector<size_t> glob_sec_idx(n_globs, size_t(-1));
    std::vector<size_t> glob_fref_idx(n_globs, size_t(-1));

    for (size_t i = 0; i < n_globs; ++i) {
        const Global& g = m->mod.globals[i];
        glob_name_idx[i] = h->owned_names.size();
        h->owned_names.push_back(g.name);
        if (auto sit = m->global_sections.find(int32_t(i)); sit != m->global_sections.end()) {
            glob_sec_idx[i] = h->owned_names.size();
            h->owned_names.push_back(sit->second);
        }
        if (g.func_target) {
            glob_fref_idx[i] = h->owned_names.size();
            h->owned_names.push_back(g.func_target->name);
        }
        if (!g.zero && !g.is_extern && !g.data.empty()) {
            h->glob_data[i].assign(g.data.begin(), g.data.end());
        }
        auto& rs = h->glob_relocs[i];
        rs.reserve(g.relocs.size());
        for (const auto& r : g.relocs) {
            FtlcGlobalReloc gr{};
            gr.offset = r.offset;
            gr.addend = r.addend;
            if (r.func) {
                if (auto it = fn_index.find(r.func); it != fn_index.end()) {
                    gr.target_kind = FTLC_TARGET_FUNC;
                    gr.target_index = it->second;
                } else {
                    gr.target_kind = FTLC_TARGET_EXTERN_FUNC;
                    gr.target_index = i32(h->owned_names.size());
                    h->owned_names.push_back(r.func->name);
                }
            } else if (r.global_index >= 0) {
                gr.target_kind = FTLC_TARGET_GLOBAL;
                gr.target_index = r.global_index;
            } else if (r.string_index >= 0) {
                gr.target_kind = FTLC_TARGET_STRING;
                gr.target_index = r.string_index;
            }
            rs.push_back(gr);
        }
    }

    // Strings
    h->str_data.reserve(m->mod.strings.size());
    h->strings.reserve(m->mod.strings.size());
    for (const String& s : m->mod.strings) {
        h->str_data.push_back(s);
    }
    for (const auto& s : h->str_data) {
        h->strings.push_back({reinterpret_cast<const uint8_t*>(s.c_str()), uint32_t(s.size() + 1)});
    }

    // Code relocations
    h->relocs.reserve(link.relocs.size());
    for (const Reloc& r : link.relocs) {
        FtlcCodeReloc cr{};
        cr.offset = r.at;
        cr.addend = r.addend;
        switch (r.kind) {
            case RelocKind::CallRel32:
            case RelocKind::A64Call26: {
                cr.kind = (r.kind == RelocKind::A64Call26) ? FTLC_RELOC_A64_CALL26 : FTLC_RELOC_CALL_REL32;
                if (auto it = fn_index.find(r.func); it != fn_index.end()) {
                    cr.target_kind = FTLC_TARGET_FUNC;
                    cr.target_index = it->second;
                } else {
                    cr.target_kind = FTLC_TARGET_EXTERN_FUNC;
                    cr.target_index = i32(h->owned_names.size());
                    h->owned_names.push_back(r.func->name);
                }
                break;
            }
            case RelocKind::Rel32:
            case RelocKind::GotPcRel:
            case RelocKind::GotTpOff:
            case RelocKind::A64AdrPage21:
            case RelocKind::A64Lo12:
            case RelocKind::A64GotPage21:
            case RelocKind::A64GotLo12:
            case RelocKind::A64TlvPage21:
            case RelocKind::A64TlvLo12:
            case RelocKind::A64TlsDescPage21:
            case RelocKind::A64TlsDescLo12:
            case RelocKind::A64TlsDescAdd:
            case RelocKind::A64TlsDescCall: {
                switch (r.kind) {
                    case RelocKind::GotTpOff: cr.kind = FTLC_RELOC_GOTTPOFF; break;
                    case RelocKind::GotPcRel: cr.kind = FTLC_RELOC_GOTPCREL; break;
                    case RelocKind::A64AdrPage21: cr.kind = FTLC_RELOC_A64_ADR_PAGE21; break;
                    case RelocKind::A64Lo12: cr.kind = FTLC_RELOC_A64_ADD_LO12; break;
                    case RelocKind::A64GotPage21: cr.kind = FTLC_RELOC_A64_GOT_PAGE21; break;
                    case RelocKind::A64GotLo12: cr.kind = FTLC_RELOC_A64_GOT_LO12; break;
                    case RelocKind::A64TlvPage21: cr.kind = FTLC_RELOC_A64_TLVP_PAGE21; break;
                    case RelocKind::A64TlvLo12: cr.kind = FTLC_RELOC_A64_TLVP_LO12; break;
                    case RelocKind::A64TlsDescPage21: cr.kind = FTLC_RELOC_A64_TLSDESC_PAGE21; break;
                    case RelocKind::A64TlsDescLo12: cr.kind = FTLC_RELOC_A64_TLSDESC_LO12; break;
                    case RelocKind::A64TlsDescAdd: cr.kind = FTLC_RELOC_A64_TLSDESC_ADD; break;
                    case RelocKind::A64TlsDescCall: cr.kind = FTLC_RELOC_A64_TLSDESC_CALL; break;
                    default: cr.kind = FTLC_RELOC_PC32; break;
                }
                if (r.is_string) {
                    cr.target_kind = FTLC_TARGET_STRING;
                    cr.target_index = r.index;
                } else {
                    const Global& g = m->mod.globals[usize(r.index)];
                    if (g.func_target) {
                        if (auto it = fn_index.find(g.func_target); it != fn_index.end()) {
                            cr.target_kind = FTLC_TARGET_FUNC;
                            cr.target_index = it->second;
                        } else {
                            cr.target_kind = FTLC_TARGET_EXTERN_FUNC;
                            cr.target_index = i32(h->owned_names.size());
                            h->owned_names.push_back(g.func_target->name);
                        }
                    } else {
                        cr.target_kind = FTLC_TARGET_GLOBAL;
                        cr.target_index = r.index;
                    }
                }
                break;
            }
            default:
                fatal("ftlc_capi: unsupported RelocKind {} in object_mode", int(r.kind));
        }
        h->relocs.push_back(cr);
    }

    // Finalize all const char* pointers now that h->owned_names will not reallocate
    for (size_t i = 0; i < h->funcs.size(); ++i) {
        h->funcs[i].name = h->owned_names[func_name_idx[i]].c_str();
        h->funcs[i].link_section = func_sec_idx[i] != size_t(-1) ? h->owned_names[func_sec_idx[i]].c_str() : nullptr;
    }
    for (size_t i = 0; i < n_globs; ++i) {
        const Global& g = m->mod.globals[i];
        FtlcGlobalSym& gs = h->globals[i];
        gs.name = h->owned_names[glob_name_idx[i]].c_str();
        gs.link_section = glob_sec_idx[i] != size_t(-1) ? h->owned_names[glob_sec_idx[i]].c_str() : nullptr;
        gs.data = h->glob_data[i].empty() ? nullptr : h->glob_data[i].data();
        gs.size = g.size;
        gs.align = g.align;
        gs.is_ro = g.readonly ? 1 : 0;
        gs.is_zero = g.zero ? 1 : 0;
        gs.is_tls = g.tls ? 1 : 0;
        gs.exported = g.exported ? 1 : 0;
        gs.is_extern = g.is_extern ? 1 : 0;
        uint8_t gused = 0;
        if (auto uit = m->global_used.find(int32_t(i)); uit != m->global_used.end()) gused = uit->second;
        gs.is_used = gused;
        gs.is_func_ref = g.func_target ? 1 : 0;
        gs.func_ref_name = glob_fref_idx[i] != size_t(-1) ? h->owned_names[glob_fref_idx[i]].c_str() : nullptr;
        gs.func_ref_extern = (g.func_target && g.func_target->undefined) ? 1 : 0;
        for (auto& gr : h->glob_relocs[i]) {
            if (gr.target_kind == FTLC_TARGET_EXTERN_FUNC)
                gr.target_name = h->owned_names[size_t(gr.target_index)].c_str();
        }
        gs.relocs = h->glob_relocs[i].empty() ? nullptr : h->glob_relocs[i].data();
        gs.n_relocs = uint32_t(h->glob_relocs[i].size());
    }
    for (auto& cr : h->relocs) {
        if (cr.target_kind == FTLC_TARGET_EXTERN_FUNC)
            cr.target_name = h->owned_names[size_t(cr.target_index)].c_str();
    }

    out->code = h->code.empty() ? nullptr : h->code.data();
    out->code_size = h->code.size();
    out->code_align = link.code_align;
    out->funcs = h->funcs.empty() ? nullptr : h->funcs.data();
    out->n_funcs = h->funcs.size();
    out->globals = h->globals.empty() ? nullptr : h->globals.data();
    out->n_globals = h->globals.size();
    out->strings = h->strings.empty() ? nullptr : h->strings.data();
    out->n_strings = h->strings.size();
    out->relocs = h->relocs.empty() ? nullptr : h->relocs.data();
    out->n_relocs = h->relocs.size();
    out->line_entries = h->line_entries.empty() ? nullptr : h->line_entries.data();
    out->n_line_entries = h->line_entries.size();
    out->cfi_rows = h->cfi_rows.empty() ? nullptr : h->cfi_rows.data();
    out->n_cfi_rows = h->cfi_rows.size();
    out->cfi_saves = h->cfi_saves.empty() ? nullptr : h->cfi_saves.data();
    out->n_cfi_saves = h->cfi_saves.size();
    out->eh_sites = h->eh_sites.empty() ? nullptr : h->eh_sites.data();
    out->n_eh_sites = h->eh_sites.size();
    out->personality_sym = h->personality_sym.empty() ? nullptr : h->personality_sym.c_str();
    out->internal_handle = h;
    return 0;
}

void ftlc_obj_result_free(FtlcObjResult* res) {
    if (res && res->internal_handle) {
        delete static_cast<FtlcObjHandle*>(res->internal_handle);
        res->internal_handle = nullptr;
    }
}

} // extern "C"

namespace {
bool raw_write_all(int fd, const void* buf, size_t len) {
    const uint8_t* p = static_cast<const uint8_t*>(buf);
    size_t rem = len;
    while (rem > 0) {
        long ret;
#if defined(__linux__) && defined(__x86_64__)
        asm volatile("syscall"
                     : "=a"(ret)
                     : "0"(1L), "D"(long(fd)), "S"(p), "d"(long(rem))
                     : "rcx", "r11", "memory");
        if (ret == -4) continue; // EINTR
#else
        return false;
#endif
        if (ret <= 0) return false;
        p += size_t(ret);
        rem -= size_t(ret);
    }
    return true;
}

template <typename T>
bool write_val(int fd, T v) {
    return raw_write_all(fd, &v, sizeof(T));
}

bool write_cstr(int fd, const char* s) {
    uint32_t n = s ? uint32_t(std::strlen(s)) : 0u;
    if (!write_val<uint32_t>(fd, n)) return false;
    return n == 0 || raw_write_all(fd, s, n);
}

bool write_opt_cstr(int fd, const char* s) {
    uint8_t present = s ? 1u : 0u;
    if (!write_val<uint8_t>(fd, present)) return false;
    return !present || write_cstr(fd, s);
}
} // namespace

extern "C" {
int ftlc_mod_compile_to_fd(FtlcMod* m, int opt_level, int fd) {
    FtlcObjResult res{};
    int rc = ftlc_mod_compile(m, opt_level, &res);
    if (rc != 0) return rc;
    bool ok = true;
    uint32_t magic = 0x46544C32u; // "FTL2"
    ok = ok && write_val<uint32_t>(fd, magic);
    ok = ok && write_val<uint32_t>(fd, res.code_align);
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.code_size));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_funcs));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_globals));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_strings));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_relocs));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_line_entries));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_cfi_rows));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_cfi_saves));
    ok = ok && write_val<uint64_t>(fd, uint64_t(res.n_eh_sites));
    ok = ok && write_opt_cstr(fd, res.personality_sym);
    if (ok && res.code_size > 0) ok = raw_write_all(fd, res.code, res.code_size);
    for (size_t i = 0; ok && i < res.n_funcs; ++i) {
        const FtlcFuncSym& f = res.funcs[i];
        ok = ok && write_val<uint64_t>(fd, f.offset);
        ok = ok && write_val<uint64_t>(fd, f.size);
        ok = ok && write_val<uint64_t>(fd, f.span_offset);
        ok = ok && write_val<uint32_t>(fd, f.entry_offset);
        ok = ok && write_val<uint32_t>(fd, f.align);
        ok = ok && write_val<int32_t>(fd, f.fold_target);
        ok = ok && write_val<uint8_t>(fd, f.exported);
        ok = ok && write_val<uint8_t>(fd, f.is_used);
        ok = ok && write_val<uint8_t>(fd, f.has_cfi);
        ok = ok && write_val<uint32_t>(fd, f.decl_loc);
        ok = ok && write_val<uint32_t>(fd, f.lines_start);
        ok = ok && write_val<uint32_t>(fd, f.n_lines);
        ok = ok && write_val<uint32_t>(fd, f.cfi_start);
        ok = ok && write_val<uint32_t>(fd, f.n_cfi);
        ok = ok && write_val<uint32_t>(fd, f.saves_start);
        ok = ok && write_val<uint32_t>(fd, f.n_saves);
        ok = ok && write_val<uint32_t>(fd, f.eh_start);
        ok = ok && write_val<uint32_t>(fd, f.n_eh);
        ok = ok && write_cstr(fd, f.name);
        ok = ok && write_opt_cstr(fd, f.link_section);
    }
    for (size_t i = 0; ok && i < res.n_globals; ++i) {
        const FtlcGlobalSym& g = res.globals[i];
        uint32_t dlen = (!g.is_zero && !g.is_extern && g.data) ? g.size : 0u;
        ok = ok && write_val<uint32_t>(fd, g.size);
        ok = ok && write_val<uint32_t>(fd, g.align);
        ok = ok && write_val<uint8_t>(fd, g.is_ro);
        ok = ok && write_val<uint8_t>(fd, g.is_zero);
        ok = ok && write_val<uint8_t>(fd, g.is_tls);
        ok = ok && write_val<uint8_t>(fd, g.exported);
        ok = ok && write_val<uint8_t>(fd, g.is_extern);
        ok = ok && write_val<uint8_t>(fd, g.is_used);
        ok = ok && write_val<uint8_t>(fd, g.is_func_ref);
        ok = ok && write_val<uint8_t>(fd, g.func_ref_extern);
        ok = ok && write_val<uint32_t>(fd, dlen);
        if (ok && dlen > 0) ok = raw_write_all(fd, g.data, dlen);
        ok = ok && write_cstr(fd, g.name);
        ok = ok && write_opt_cstr(fd, g.link_section);
        ok = ok && write_opt_cstr(fd, g.func_ref_name);
        ok = ok && write_val<uint32_t>(fd, g.n_relocs);
        for (uint32_t j = 0; ok && j < g.n_relocs; ++j) {
            const FtlcGlobalReloc& gr = g.relocs[j];
            ok = ok && write_val<uint32_t>(fd, gr.offset);
            ok = ok && write_val<uint8_t>(fd, gr.target_kind);
            ok = ok && write_val<int32_t>(fd, gr.target_index);
            ok = ok && write_val<int64_t>(fd, gr.addend);
            ok = ok && write_opt_cstr(fd, gr.target_name);
        }
    }
    for (size_t i = 0; ok && i < res.n_strings; ++i) {
        const FtlcStringSym& s = res.strings[i];
        ok = ok && write_val<uint32_t>(fd, s.size);
        if (ok && s.size > 0) ok = raw_write_all(fd, s.data, s.size);
    }
    for (size_t i = 0; ok && i < res.n_relocs; ++i) {
        const FtlcCodeReloc& cr = res.relocs[i];
        ok = ok && write_val<uint32_t>(fd, cr.offset);
        ok = ok && write_val<uint8_t>(fd, cr.kind);
        ok = ok && write_val<uint8_t>(fd, cr.target_kind);
        ok = ok && write_val<int32_t>(fd, cr.target_index);
        ok = ok && write_val<int64_t>(fd, cr.addend);
        ok = ok && write_opt_cstr(fd, cr.target_name);
    }
    if (ok && res.n_line_entries > 0)
        ok = raw_write_all(fd, res.line_entries, res.n_line_entries * sizeof(FtlcLineEntry));
    if (ok && res.n_cfi_rows > 0)
        ok = raw_write_all(fd, res.cfi_rows, res.n_cfi_rows * sizeof(FtlcCfiRow));
    if (ok && res.n_cfi_saves > 0)
        ok = raw_write_all(fd, res.cfi_saves, res.n_cfi_saves * sizeof(FtlcCfiSave));
    if (ok && res.n_eh_sites > 0)
        ok = raw_write_all(fd, res.eh_sites, res.n_eh_sites * sizeof(FtlcEhSite));
    ftlc_obj_result_free(&res);
    return ok ? 0 : -1;
}

} // extern "C"
