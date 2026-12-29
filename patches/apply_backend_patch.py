#!/usr/bin/env python3
"""
Apply minimal, clean object-mode backend patches to rysana-os/ftlc v0.5.5
so its IR optimizer + x86-64 codegen can be compiled as a standalone C library
(libftlc_backend.so) for rustc_codegen_ftlc.

Changes (~40 lines total):
  1. src/ir/ir.h:
     - Function: `is_indirect_sentinel : 1` bitfield (zero size increase)
     - Global: `is_extern`, `exported`, `Function* func_target`
     - Global::Reloc: `Function* func`
     - Module: `bool object_mode`
  2. src/ir/inline.cpp:
     - Under `m.object_mode`, keep functions referenced via Global::func_target / Global::Reloc::func reachable
  3. src/ir/constants.cpp:
     - Never constant-fold loads from `is_extern` or `exported` mutable globals
  4. src/ir/pipeline.cpp:
     - Under `m.object_mode`, preserve strict SysV AMD64 ABI (skip cross-function ABI rewriting)
  5. src/backend/backend.h:
     - Add `RelocKind::GotPcRel`
     - Add `Executable::finish_image()` returning `const LinkImage&` without invoking `write_executable`
  6. src/arch/x64/codegen.cpp:
     - Support `SymReloc::got` -> `RelocKind::GotPcRel`
     - Support `is_got_addr(i)` for `is_extern` globals & function-address taking (PIE-safe `mov r, [rip + sym@GOTPCREL]` / `lea r, [rip + sym]`)
     - Disable `ImageMark` PIE anchoring under `mod_.object_mode`
     - Support indirect calls via `is_indirect_sentinel` (`ops[0]` -> R11, `ops[1..]` -> SysV args, `call r11` / `jmp r11`)
     - Implement `Executable::finish_image()`
"""
import sys
from pathlib import Path

root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(".")

def patch(rel: str, old: str, new: str):
    p = root / rel
    s = p.read_text()
    if new in s:
        print(f"already patched: {rel}")
        return
    assert old in s, f"pattern not found in {rel}:\n{old}"
    assert s.count(old) == 1, f"pattern matched multiple times in {rel} ({s.count(old)})"
    p.write_text(s.replace(old, new, 1))
    print(f"patched: {rel}")

# 1. src/ir/ir.h
patch(
    "src/ir/ir.h",
    "    bool weak_inline : 1 = false;\n    bool no_popcnt : 1 = false;\n",
    "    bool weak_inline : 1 = false;\n    bool no_popcnt : 1 = false;\n    bool is_indirect_sentinel : 1 = false;\n",
)
patch(
    "src/ir/ir.h",
    """    bool lazy_guard = false;
    bool readonly = false;
    struct Reloc {
        u32 offset;
        i32 string_index;
        i32 global_index = -1;
        i64 addend = 0;
    };""",
    """    bool lazy_guard = false;
    bool readonly = false;
    bool is_extern = false;
    bool exported = false;
    Function* func_target = nullptr;
    struct Reloc {
        u32 offset;
        i32 string_index;
        i32 global_index = -1;
        i64 addend = 0;
        Function* func = nullptr;
    };""",
)
patch(
    "src/ir/ir.h",
    "    bool reactor = false;\n    bool strip = false;\n",
    "    bool reactor = false;\n    bool strip = false;\n    bool object_mode = false;\n",
)

# 2. src/ir/inline.cpp: keep functions referenced by globals/vtables reachable + inline 2-word ret2/CallHi functions
patch(
    "src/ir/inline.cpp",
    """        take_flags(g);
        set_imm(call, i64(splices_.size()));
        splices_.push_back({call, begin, u32(spliced_.size()) - begin});
        last_head_ = call->block;
        if (call->ty != Ty::None && !gi.back()->ops.empty()) {
            repl_.set(call, vmap[gi.back()->ops[0]->id]);
        }
        return true;
    }
    void flush_splices() {
        if (splices_.empty()) return;
        thread_local Vec<Inst*> out;
        auto pending = [&](const Inst* i) {
            return i->op == Op::Call && u64(i->imm) < splices_.size()
                && splices_[i->imm].call == i;
        };
        for (const Splice& p : splices_) {
            if (!pending(p.call)) continue;
            Block* b = p.call->block;
            out.clear();
            for (Inst* i : b->insts)
                if (!pending(i)) {
                    out.push_back(i);
                } else {""",
    """        take_flags(g);
        set_imm(call, i64(splices_.size()));
        splices_.push_back({call, begin, u32(spliced_.size()) - begin});
        last_head_ = call->block;
        if (call->ty != Ty::None && !gi.back()->ops.empty()) {
            repl_.set(call, vmap[gi.back()->ops[0]->id]);
        }
        if (Inst* hi = find_call_hi(call)) {
            if (gi.back()->ops.size() >= 2) {
                repl_.set(hi, vmap[gi.back()->ops[1]->id]);
            } else {
                Inst* z = f_.new_inst(hi->ty == Ty::F64 ? Op::FConst : Op::Const, hi->ty);
                z->block = call->block;
                spliced_.push_back(z);
                splices_.back().n++;
                repl_.set(hi, z);
            }
            if (hi->block != call->block) {
                hi->block->erase_at(hi->block->index_of(hi));
            } else {
                hi->imm = -2;
            }
        }
        return true;
    }
    void flush_splices() {
        if (splices_.empty()) return;
        thread_local Vec<Inst*> out;
        auto pending = [&](const Inst* i) {
            return i->op == Op::Call && u64(i->imm) < splices_.size()
                && splices_[i->imm].call == i;
        };
        for (const Splice& p : splices_) {
            if (!pending(p.call)) continue;
            Block* b = p.call->block;
            out.clear();
            for (Inst* i : b->insts)
                if (i->op == Op::CallHi && i->imm == -2) {
                    continue;
                } else if (!pending(i)) {
                    out.push_back(i);
                } else {""",
)
patch(
    "src/ir/inline.cpp",
    """        Vec<Inst*> allocas;
        Vec<Pair<Block*, Inst*>> rets;""",
    """        Vec<Inst*> allocas;
        struct RetSite { Block* b; Inst* lo; Inst* hi; };
        Vec<RetSite> rets;""",
)
patch(
    "src/ir/inline.cpp",
    """                if (gi->op == Op::Ret) {
                    rets.push_back({nb, gi->ops.empty() ? nullptr : gi->ops[0]});
                    ni->op = Op::Br;
                    ni->ty = Ty::None;
                    ni->ops.clear();
                }""",
    """                if (gi->op == Op::Ret) {
                    rets.push_back({nb, gi->ops.empty() ? nullptr : gi->ops[0], gi->ops.size() >= 2 ? gi->ops[1] : nullptr});
                    ni->op = Op::Br;
                    ni->ty = Ty::None;
                    ni->ops.clear();
                }""",
)
patch(
    "src/ir/inline.cpp",
    """        Block* b = call->block;
        Block* cont = b;
        auto pos = find(b->insts, call);
        head->set_insts(Vec<Inst*>(b->insts.begin(), pos));
        for (Inst* i : head->insts) i->block = head;
        b->erase_range(0, usize(pos - b->insts.begin()) + 1);""",
    """        Inst* hi = find_call_hi(call);
        Block* b = call->block;
        Block* cont = b;
        auto pos = find(b->insts, call);
        head->set_insts(Vec<Inst*>(b->insts.begin(), pos));
        for (Inst* i : head->insts) i->block = head;
        b->erase_range(0, usize(pos - b->insts.begin()) + 1);
        if (hi) hi->block->erase_at(hi->block->index_of(hi));""",
)
patch(
    "src/ir/inline.cpp",
    """        for (auto& [rb, v] : rets) {
            rb->succs.push_back(cont);
            cont->preds.push_back(rb);
        }
        IRBuilder(f_, b).make(Op::Br, Ty::None);
        b->succs.push_back(bmap[0]);
        bmap[0]->preds.push_back(b);
        if (call->ty != Ty::None) {
            Inst* result = nullptr;
            if (rets.size() == 1) {
                result = vmap[rets[0].second];
            } else if (rets.empty()) {
                result = f_.new_inst(call->ty == Ty::F64 ? Op::FConst : Op::Const, call->ty);
                cont->insert_at(0, result);
            } else {
                result = f_.new_inst(Op::Phi, call->ty);
                for (auto& [rb, v] : rets) result->ops.push_back(vmap[v]);
                cont->insert_at(0, result);
            }
            if (g.allocator > 0 && !result->is_const() && result->op != Op::Arg)
                result->fresh = true, touch(result);
            repl_.set(call, result);
        }""",
    """        for (auto& r : rets) {
            r.b->succs.push_back(cont);
            cont->preds.push_back(r.b);
        }
        IRBuilder(f_, b).make(Op::Br, Ty::None);
        b->succs.push_back(bmap[0]);
        bmap[0]->preds.push_back(b);
        if (call->ty != Ty::None) {
            Inst* result = nullptr;
            if (rets.size() == 1) {
                result = vmap[rets[0].lo];
            } else if (rets.empty()) {
                result = f_.new_inst(call->ty == Ty::F64 ? Op::FConst : Op::Const, call->ty);
                cont->insert_at(0, result);
            } else {
                result = f_.new_inst(Op::Phi, call->ty);
                for (auto& r : rets) result->ops.push_back(vmap[r.lo]);
                cont->insert_at(0, result);
            }
            if (g.allocator > 0 && !result->is_const() && result->op != Op::Arg)
                result->fresh = true, touch(result);
            repl_.set(call, result);
        }
        if (hi) {
            Inst* hi_res = nullptr;
            bool any_hi = std::any_of(rets.begin(), rets.end(), [](const RetSite& r) { return r.hi != nullptr; });
            if (rets.size() == 1 && rets[0].hi) {
                hi_res = vmap[rets[0].hi];
            } else if (rets.empty() || !any_hi) {
                hi_res = f_.new_inst(hi->ty == Ty::F64 ? Op::FConst : Op::Const, hi->ty);
                cont->insert_at(0, hi_res);
            } else {
                hi_res = f_.new_inst(Op::Phi, hi->ty);
                for (auto& r : rets) {
                    Inst* rv = r.hi ? vmap[r.hi] : nullptr;
                    if (!rv) {
                        rv = f_.new_inst(hi->ty == Ty::F64 ? Op::FConst : Op::Const, hi->ty);
                        r.b->insert_at(r.b->insts.size() - 1, rv);
                    }
                    hi_res->ops.push_back(rv);
                }
                cont->insert_at(0, hi_res);
            }
            repl_.set(hi, hi_res);
        }""",
)
patch(
    "src/ir/inline.cpp",
    "            if (rt && rt->op == Op::Ret && (rt->ops.empty() || known(rt->ops[0]))) {\n",
    "            if (rt && rt->op == Op::Ret && rt->ops.size() <= 1 && (rt->ops.empty() || known(rt->ops[0]))) {\n",
)
patch(
    "src/ir/inline.cpp",
    """    bool guard_inline(Inst* call, usize max_clone) {
        flush_splices();
        GuardPlan plan;""",
    """    bool guard_inline(Inst* call, usize max_clone) {
        flush_splices();
        if (find_call_hi(call)) return false;
        GuardPlan plan;""",
)
patch(
    "src/ir/inline.cpp",
    """    void take_flags(const Function& g) {
        f_.calls_vec_alloc |= g.calls_vec_alloc, f_.stack_vectors |= g.stack_vectors;
        f_.may_div |= g.may_div;
        f_.constant_p |= g.constant_p;
    }""",
    """    Inst* find_call_hi(Inst* call) const {
        if (!f_.has_call_hi) return nullptr;
        for (Inst* u : call->block->insts)
            if (u->op == Op::CallHi && !u->ops.empty() && u->ops[0] == call) return u;
        for (Block* blk : f_.blocks)
            if (blk != call->block)
                for (Inst* u : blk->insts)
                    if (u->op == Op::CallHi && !u->ops.empty() && u->ops[0] == call) return u;
        return nullptr;
    }
    void take_flags(const Function& g) {
        f_.calls_vec_alloc |= g.calls_vec_alloc, f_.stack_vectors |= g.stack_vectors;
        f_.may_div |= g.may_div;
        f_.constant_p |= g.constant_p;
        f_.has_call_hi |= g.has_call_hi;
    }""",
)
patch(
    "src/ir/inline.cpp",
    "    for (const auto& [w, name] : m.host_exports) visit(w);\n",
    """    for (const auto& [w, name] : m.host_exports) visit(w);
    if (m.object_mode) {
        for (const Global& g : m.globals) {
            if (g.func_target && !g.func_target->undefined) visit(g.func_target);
            for (const auto& r : g.relocs)
                if (r.func && !r.func->undefined) visit(r.func);
        }
    }
""",
)
patch(
    "src/ir/inline.cpp",
    """                if (!ok && !vector_only && gs <= loop_plain_limit && !g->is_runtime && size < cap && !recursive[gi]
                    && !site_cold() && !makes_non_cold_call(*g)
                    && none_of(c->ops, big_local_address)
                    && runs_every_iteration(*f, c->block))
                    ok = true;""",
    """                if (!ok && !vector_only && gs <= (m.object_mode && !has_cycle(*g) ? u32(160) : loop_plain_limit)
                    && !g->is_runtime && size < cap && !recursive[gi]
                    && !site_cold() && !makes_non_cold_call(*g)
                    && (m.object_mode || none_of(c->ops, big_local_address))
                    && runs_every_iteration(*f, c->block))
                    ok = true;""",
)

# 3. src/ir/constants.cpp: don't constant-fold external or exported globals
patch(
    "src/ir/constants.cpp",
    """        if (name == "environ" || name == "__ftl_envp" || name == "__ftl_tls_info") written[g] = taken[g] = 1;
        if (m.globals[g].readonly) written[g] = 0;""",
    """        if (name == "environ" || name == "__ftl_envp" || name == "__ftl_tls_info"
            || m.globals[g].is_extern || m.globals[g].exported)
            written[g] = taken[g] = 1;
        if (m.globals[g].readonly && !m.globals[g].is_extern) written[g] = 0;""",
)

# 4. src/ir/pipeline.cpp: preserve SysV ABI under object_mode
patch(
    "src/ir/pipeline.cpp",
    """    if (level >= 2) propagate_constant_arguments(m);
    pass_in_registers(m);
    if constexpr (target_has_two_word_return) return_in_registers(m);""",
    """    if (!m.object_mode) {
        if (level >= 2) propagate_constant_arguments(m);
        pass_in_registers(m);
        if constexpr (target_has_two_word_return) return_in_registers(m);
    }""",
)

# 5. src/backend/backend.h: add GotPcRel, GotTpOff and finish_image()
patch(
    "src/backend/backend.h",
    "    A64TpSub12,\n};",
    "    A64TpSub12,\n    GotPcRel,\n    GotTpOff,\n};",
)
patch(
    "src/backend/backend.h",
    "    Vec<FuncDebug> funcs;\n",
    """    struct FuncSpan {
        IR::Function* func = nullptr;
        IR::Function* folded_into = nullptr;
        u32 span_start = 0;
        u32 span_size = 0;
        u32 entry_offset = 0;
        u32 align = 16;
    };
    Vec<FuncDebug> funcs;
    Vec<FuncSpan> func_spans;
""",
)
patch(
    "src/backend/backend.h",
    "    void write(const char* path);\n",
    "    void write(const char* path);\n    const struct LinkImage& finish_image();\n",
)
patch(
    "src/backend/backend.h",
    "    if (target_os_unix && none_of(m.funcs, [](const auto* f) { return f->name == \"__ftl_clone\"; }))\n",
    "    if (!m.object_mode && target_os_unix && none_of(m.funcs, [](const auto* f) { return f->name == \"__ftl_clone\"; }))\n",
)

# 6. src/arch/x64/codegen.cpp
patch(
    "src/arch/x64/codegen.cpp",
    """        if (Function* same = fold_into(f, fc, pooled)) {
            f->text_pos = same->text_pos;
            return;
        }
        if (!f->fnptr_table.empty()) append_table(f);
        const usize entry_align = fc.line_aligned ? 64 : optimize && !fc.never ? 16 : 1;
        while (a.pos() & (entry_align - 1)) a.byte(0x90);
        if (fc.line_aligned) link.code_align = max<u32>(link.code_align, 64);
        if (f->align > 16) {
            while ((a.pos() + fc.entry) % f->align) a.byte(0x90);
            link.code_align = max(link.code_align, f->align);
        }
        usize base = a.pos();
        f->text_pos = i64(base + fc.entry);
        a.code.resize(base + fc.a.code.size());
        if (!fc.a.code.empty()) std::memcpy(a.code.data() + base, fc.a.code.data(), fc.a.code.size());""",
    """        if (Function* same = fold_into(f, fc, pooled)) {
            f->text_pos = same->text_pos;
            if (mod && mod->object_mode) link.func_spans.push_back({f, same, 0, 0, 0, 16});
            return;
        }
        const usize entry_align = fc.line_aligned ? 64 : optimize && !fc.never ? 16 : 1;
        usize span_start = a.pos();
        if (!f->fnptr_table.empty()) {
            while (a.pos() % 8) a.byte(0xCC);
            span_start = a.pos();
            append_table(f);
            while (a.pos() & (entry_align - 1)) a.byte(0x90);
        } else {
            while (a.pos() & (entry_align - 1)) a.byte(0x90);
            if (f->align > 16) {
                while ((a.pos() + fc.entry) % f->align) a.byte(0x90);
            }
            span_start = a.pos();
        }
        if (fc.line_aligned) link.code_align = max<u32>(link.code_align, 64);
        if (f->align > 16) {
            while ((a.pos() + fc.entry) % f->align) a.byte(0x90);
            link.code_align = max(link.code_align, f->align);
        }
        usize base = a.pos();
        f->text_pos = i64(base + fc.entry);
        a.code.resize(base + fc.a.code.size());
        if (!fc.a.code.empty()) std::memcpy(a.code.data() + base, fc.a.code.data(), fc.a.code.size());
        if (mod && mod->object_mode) {
            u32 salign = u32(max<usize>(entry_align, f->align > 16 ? f->align : 16));
            link.func_spans.push_back({f, nullptr, u32(span_start), u32(a.pos() - span_start),
                                       u32(usize(f->text_pos) - span_start), salign});
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    "    bool rel = false;\n    bool image = false;\n};",
    "    bool rel = false;\n    bool image = false;\n    bool got = false;\n    bool gottpoff = false;\n};",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    void add_abs(const SymReloc& r) {
        if (r.image) [[unlikely]]
            return add_image(r);
        RelocKind k = r.code ? RelocKind::Abs32Code
                    : r.tls  ? RelocKind::TpOff32
                    : r.rel  ? RelocKind::Rel32
                             : RelocKind::Abs32;
        link.relocs.push_back({r.at, k, r.is_string, r.index, r.addend});
    }""",
    """    void add_abs(const SymReloc& r) {
        if (r.image) [[unlikely]]
            return add_image(r);
        RelocKind k = r.gottpoff ? RelocKind::GotTpOff
                    : r.got  ? RelocKind::GotPcRel
                    : r.code ? RelocKind::Abs32Code
                    : r.tls  ? RelocKind::TpOff32
                    : r.rel  ? RelocKind::Rel32
                             : RelocKind::Abs32;
        link.relocs.push_back({r.at, k, r.is_string, r.index, r.addend});
    }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    bool is_tls_addr(Inst* i) const {
        return i->op == Op::GlobalAddr && i->imm >= 0 && mod_.globals[i->imm].tls;
    }""",
    """    bool is_tls_addr(Inst* i) const {
        return i->op == Op::GlobalAddr && i->imm >= 0 && mod_.globals[i->imm].tls;
    }
    bool is_got_addr(const Inst* i) const {
        if (i->op != Op::GlobalAddr || i->imm < 0) return false;
        const IR::Global& g = mod_.globals[i->imm];
        return g.is_extern || g.func_target != nullptr;
    }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    "                if (is_materializable(i->op) && !is_tls_addr(i)\n",
    "                if (is_materializable(i->op) && !is_tls_addr(i) && !is_got_addr(i)\n",
)
patch(
    "src/arch/x64/codegen.cpp",
    "    bool plain_symbol(Inst* i) const { return i->op == Op::StrAddr || (i->op == Op::GlobalAddr && !is_tls_addr(i)); }\n",
    "    bool plain_symbol(Inst* i) const { return i->op == Op::StrAddr || (i->op == Op::GlobalAddr && !is_tls_addr(i) && !is_got_addr(i)); }\n",
)
patch(
    "src/arch/x64/codegen.cpp",
    "            bool anchored = !u.value && symbols[u.at].size() > own_bases && only_address(u.add);\n",
    "            bool anchored = !mod_.object_mode && !u.value && symbols[u.at].size() > own_bases && only_address(u.add);\n",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    void load_base(Reg r, Inst* v) {
        if (!is_anchor(v)) return with_mem(symbol_ref(v), [&](const Mem& m) { a_.lea(r, m); });""",
    """    void load_base(Reg r, Inst* v) {
        if (mod_.object_mode && is_tls_addr(v)) {
            a_.rip_rel = true;
            a_.mov_rm(r, Mem{NoReg, NoReg, 1, 0}, true);
            a_.rip_rel = false;
            out_.abs.push_back({u32(a_.last_abs_disp), i32(v->imm), 0, false, true, false, false, false, true, false, false, true});
            // add r, QWORD PTR fs:[0]
            u8 rc = u8(r);
            a_.byte(0x64);
            a_.byte(u8(0x48 | ((rc >> 3) << 2)));
            a_.byte(0x03);
            a_.byte(u8(((rc & 7) << 3) | 0x04));
            a_.byte(0x25);
            a_.u32le(0);
            return;
        }
        if (is_got_addr(v)) {
            const IR::Global& g = mod_.globals[v->imm];
            bool use_got = g.is_extern || (g.func_target && g.func_target->undefined);
            a_.rip_rel = true;
            if (use_got) a_.mov_rm(r, Mem{NoReg, NoReg, 1, 0}, true);
            else a_.lea(r, Mem{NoReg, NoReg, 1, 0});
            a_.rip_rel = false;
            out_.abs.push_back({u32(a_.last_abs_disp), i32(v->imm), 0, false, false, false, false, false, true, false, use_got, false});
            return;
        }
        if (!is_anchor(v)) return with_mem(symbol_ref(v), [&](const Mem& m) { a_.lea(r, m); });""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """            case Op::StrAddr:
            case Op::GlobalAddr: {
                Reg d = dest(i, STmp);
                if (shared_base(i)) {
                    load_base(d, i);""",
    """            case Op::StrAddr:
            case Op::GlobalAddr: {
                Reg d = dest(i, STmp);
                if (shared_base(i) || is_got_addr(i) || (mod_.object_mode && is_tls_addr(i))) {
                    load_base(d, i);""",
)

# Indirect calls via is_indirect_sentinel (ops[0] = fn ptr -> R11, ops[1..] = SysV args, call r11)
patch(
    "src/arch/x64/codegen.cpp",
    """            case Op::Call: {
                const ThinVec<Function*>& table = i->callee ? i->callee->fnptr_table : no_table_;""",
    """            case Op::Call: {
                if (i->callee && i->callee->is_indirect_sentinel) {
                    save_before_call(i);
                    Vec<Move> moves = std::move(call_moves_);
                    moves.clear();
                    moves.reserve(i->ops.size());
                    Vec<Inst*> stack_args;
                    int gi = 0, fi = 0;
                    for (usize k = 1; k < i->ops.size(); ++k) {
                        Inst* o = i->ops[k];
                        if (Reg r = next_arg_reg(sse_arg(o->ty), gi, fi); r != NoReg) moves.push_back({r, o});
                        else stack_args.push_back(o);
                    }
                    i32 stack_bytes = i32(stack_args.size()) * 8;
                    if (stack_args.size() % 2) {
                        a_.alu_ri(Alu::Sub, RSP, 8, true);
                        stack_bytes += 8;
                    }
                    for (usize k = stack_args.size(); k-- > 0;) {
                        Inst* o = stack_args[k];
                        if (in_reg(o) && !is_xmm(reg_of(o))) a_.push(reg_of(o));
                        else if (spilled(o)) a_.push_m(spill_mem(loc_[o->id]));
                        else if (!in_reg(o) && is_imm32(o)) a_.push_imm(i32(o->imm));
                        else { move_to(R11, o); a_.push(R11); }
                    }
                    moves.push_back({R10, i->ops[0]});
                    parallel_move(moves);
                    call_moves_ = std::move(moves);
                    release_tmps();
                    leave_avx();
                    a_.byte(0x41), a_.byte(0xFF), a_.byte(0xD2); // call r10
                    if (stack_bytes) a_.alu_ri(Alu::Add, RSP, stack_bytes, true);
                    load_pinned_masks();
                    if (i->ty != Ty::None) finish(i, sse_arg(i->ty) ? XMM0 : RAX);
                    if (!(mod_.object_mode && f_.has_call_hi && call_hi(i))) restore_after_call(i);
                    return;
                }
                const ThinVec<Function*>& table = i->callee ? i->callee->fnptr_table : no_table_;""",
)

# Don't fold TLS GlobalAddr into %fs:[tpoff] memory operands under object_mode (use GOTTPOFF load_base instead)
patch(
    "src/arch/x64/codegen.cpp",
    "            if (is_tls_addr(i) && !skip_[i->id] && !uses_[i->id].empty() && only_accesses(only_accesses, i))\n",
    "            if (!mod_.object_mode && is_tls_addr(i) && !skip_[i->id] && !uses_[i->id].empty() && only_accesses(only_accesses, i))\n",
)

# Keep every Op::CallHi immediately adjacent to its Op::Call BEFORE compute_positions() & compute_scratch_points()
patch(
    "src/arch/x64/codegen.cpp",
    "        compute_positions();\n",
    """        {
            Vec<Pair<Block*, Inst*>> his;
            for (Block* b : f_.blocks)
                for (Inst* i : b->insts)
                    if (i->op == Op::CallHi && !i->ops.empty()) his.push_back({b, i});
            for (auto [b, hi] : his) {
                f_.has_call_hi = true;
                Inst* call = hi->ops[0];
                if (!call || !call->block) continue;
                usize k = b->index_of(hi);
                if (k >= b->insts.size()) continue;
                if (call->block != b) {
                    b->erase_at(k);
                    usize ci = call->block->index_of(call);
                    if (ci < call->block->insts.size()) call->block->insert_at(ci + 1, hi);
                } else {
                    usize ci = b->index_of(call);
                    if (ci < b->insts.size()) {
                        if (ci < k && ci + 1 != k) {
                            b->edit_insts([&](Vec<Inst*>& v) {
                                v.erase(v.begin() + k);
                                v.insert(v.begin() + ci + 1, hi);
                            });
                        } else if (k < ci) {
                            b->edit_insts([&](Vec<Inst*>& v) {
                                v.erase(v.begin() + k);
                                v.insert(v.begin() + ci, hi);
                            });
                        }
                    }
                }
            }
            // Deduplicate if multiple CallHi instructions reference the same Call
            for (Block* b : f_.blocks) {
                for (usize k = 1; k < b->insts.size(); ++k) {
                    Inst* h = b->insts[k];
                    if (h->op == Op::CallHi && !h->ops.empty() && b->insts[k - 1]->op == Op::CallHi
                        && !b->insts[k - 1]->ops.empty() && b->insts[k - 1]->ops[0] == h->ops[0]) {
                        Inst* keep = b->insts[k - 1];
                        for (Block* ob : f_.blocks)
                            for (Inst* oi : ob->insts)
                                for (Inst*& op : oi->ops)
                                    if (op == h) op = keep;
                        b->erase_at(k--);
                    }
                }
            }
        }
        compute_positions();
""",
)
patch(
    "src/arch/x64/codegen.cpp",
    "        if (!c->callee || !c->callee->reg_ret) return nullptr;\n",
    "        if (!c->callee || (!c->callee->reg_ret && !mod_.object_mode)) return nullptr;\n",
)

# Never treat is_indirect_sentinel calls as tail jumps (we emit `call *r11`, not `jmp *r11`)
patch(
    "src/arch/x64/codegen.cpp",
    "        if ((!opt_ && !o0_tail(c)) || c->op != Op::Call || !c->callee || has_stack_args(c)) return false;\n",
    "        if ((!opt_ && !o0_tail(c)) || c->op != Op::Call || !c->callee || c->callee->is_indirect_sentinel || has_stack_args(c)) return false;\n",
)

# Set %eax = fi (SysV AMD64 XMM arg count) before external calls in object_mode (for variadic libc printf/etc.)
patch(
    "src/arch/x64/codegen.cpp",
    """                } else {
                    out_.calls.push_back({a_.call(), i->callee});
                }""",
    """                } else {
                    if (mod_.object_mode && i->callee && i->callee->undefined) a_.mov_r_i32(RAX, u32(fi));
                    out_.calls.push_back({a_.call(), i->callee});
                }""",
)

# Defer restore_after_call(i) until after Op::CallHi finishes (preserving segments_before/after on CallHi)
patch(
    "src/arch/x64/codegen.cpp",
    """                load_pinned_masks();
                if (i->ty != Ty::None) finish(i, sse_arg(i->ty) ? XMM0 : RAX);
                restore_after_call(i);
                return;
            }
            case Op::Syscall: {""",
    """                load_pinned_masks();
                if (i->ty != Ty::None) finish(i, sse_arg(i->ty) ? XMM0 : RAX);
                if (!(mod_.object_mode && f_.has_call_hi && call_hi(i))) restore_after_call(i);
                return;
            }
            case Op::Syscall: {""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """            case Op::CallHi:
                if (prev_inst_ != i->ops[0]) fatal("internal: a call's second result apart from the call");
                if (tail_call(i->ops[0])) return;
                return finish(i, second_ret_reg(i->ops[0], i));""",
    """            case Op::CallHi:
                if (prev_inst_ != i->ops[0])
                    fatal("internal: a call's second result apart from the call in {} (op0={}, prev={})",
                          f_.name, op_name(i->ops[0]->op), prev_inst_ ? op_name(prev_inst_->op) : "null");
                if (tail_call(i->ops[0])) return;
                finish(i, second_ret_reg(i->ops[0], i));
                if (mod_.object_mode) restore_after_call(i->ops[0]);
                return;""",
)

# Add Executable::finish_image() right before Executable::write()
patch(
    "src/arch/x64/codegen.cpp",
    "void Executable::write(const char* path) {\n",
    """const LinkImage& Executable::finish_image() {
    IR::Module& m = *m_;
    Image& img = s_->img;
    usize code = img.a.code.size() + 512, relocs = img.link.relocs.size() + 16;
    auto code_of = [](const Function* f) -> FuncCode& { return *static_cast<FuncCode*>(f->code); };
    for (const Function* f : m.funcs)
        if (f->code) code += code_of(f).a.code.size() + 15, relocs += code_of(f).abs.size() + code_of(f).calls.size();
    img.a.code.reserve(code);
    img.link.relocs.reserve(relocs);
    img.link.debug = opts_.debug, img.link.input = opts_.input, img.link.cxx = opts_.cxx;
    img.link.symbols = opts_.symbols;
    for (Function* f : m.funcs) {
        if (!f->code) continue;
        img.append(f, code_of(f));
        delete &code_of(f);
        f->code = nullptr;
    }
    img.link.code = img.a.code.data(), img.link.code_size = img.a.code.size();
    return img.link;
}

void Executable::write(const char* path) {
""",
)

print("All FTLC object-mode backend patches applied cleanly!")
