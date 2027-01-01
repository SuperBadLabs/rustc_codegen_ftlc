#!/usr/bin/env python3
"""
Apply minimal, clean object-mode backend patches to rysana-os/ftlc v0.5.7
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
    "    bool weak_inline : 1 = false;\n    bool no_popcnt : 1 = false;\n    bool is_indirect_sentinel : 1 = false;\n    bool is_variadic : 1 = false;\n",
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

# 4. src/ir/pipeline.cpp: preserve SysV ABI + post-inline devirtualization under object_mode
patch(
    "src/ir/pipeline.cpp",
    """    if (level >= 2 && inline_calls(m)) {
        mark_allocators();
        fold_unwritten_globals(m);
    }
    if (level >= 2) propagate_constant_arguments(m);
    pass_in_registers(m);
    if constexpr (target_has_two_word_return) return_in_registers(m);""",
    """    if (level >= 2 && inline_calls(m)) {
        mark_allocators();
        fold_unwritten_globals(m);
    }
    if (m.object_mode && level >= 2) {
        u32 devirt_count = 0;
        for (Function* f : m.funcs) {
            if (!f || f->blocks.empty()) continue;
            for (Block* b : f->blocks) {
                for (Inst* i : b->insts) {
                    if (i->op != Op::Call || !i->callee || !i->callee->is_indirect_sentinel || i->ops.empty())
                        continue;
                    if (!i->callee->restrict_params.empty()) continue;
                    Inst* fp = i->ops[0];
                    for (int step = 0; step < 4 && fp; ++step) {
                        if (fp->op == Op::Copy || fp->op == Op::Bitcast)
                            fp = fp->ops.empty() ? nullptr : fp->ops[0];
                        else
                            break;
                    }
                    if (!fp || fp->op != Op::GlobalAddr || fp->imm < 0 || usize(fp->imm) >= m.globals.size())
                        continue;
                    Function* target = m.globals[usize(fp->imm)].func_target;
                    if (!target || target->params.size() != i->ops.size() - 1
                        || (i->ty == Ty::None) != (target->ret_ty == Ty::None))
                        continue;
                    i->callee = target;
                    i->ops.erase(i->ops.begin());
                    ++devirt_count;
                }
            }
        }
        if (devirt_count > 0 && inline_calls(m)) {
            mark_allocators();
            fold_unwritten_globals(m);
        }
    }
    if (!m.object_mode) {
        if (level >= 2) propagate_constant_arguments(m);
        pass_in_registers(m);
        if constexpr (target_has_two_word_return) return_in_registers(m);
    }""",
)

# 5. src/backend/backend.h: add GotPcRel, GotTpOff and finish_image()
patch(
    "src/backend/backend.h",
    "    A64TpSub12,\n};",
    """    A64TpSub12,
    GotPcRel,
    GotTpOff,
    A64GotPage21,
    A64GotLo12,
    A64TlvPage21,
    A64TlvLo12,
    A64TlsDescPage21,
    A64TlsDescLo12,
    A64TlsDescAdd,
    A64TlsDescCall,
};""",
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
                    if (mod_.object_mode && i->callee && i->callee->undefined && i->callee->is_variadic) a_.mov_r_i32(RAX, u32(fi));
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

# 7. src/ir/passes.h: raise split_local_max to 512 for Rust iterator/tuple aggregates
patch(
    "src/ir/passes.h",
    "constexpr i64 split_local_max = 256;\n",
    "constexpr i64 split_local_max = 512;\n",
)

# 8. src/ir/{alias.cpp,slp.cpp,loop_driver.h,branches.cpp}: pack nonnull as bit 1 of restrict_params (zero Function size increase!)
patch(
    "src/ir/alias.cpp",
    "                        } else if (usize(i->imm) < f.restrict_params.size() && f.restrict_params[i->imm]) {\n",
    "                        } else if (usize(i->imm) < f.restrict_params.size() && (f.restrict_params[i->imm] & 1)) {\n",
)
patch(
    "src/ir/slp.cpp",
    "            if (const Inst* t = x.t[k]; t->op == Op::Arg && usize(t->imm) < f_.restrict_params.size() && f_.restrict_params[t->imm]) base = t;\n",
    "            if (const Inst* t = x.t[k]; t->op == Op::Arg && usize(t->imm) < f_.restrict_params.size() && (f_.restrict_params[t->imm] & 1)) base = t;\n",
)
patch(
    "src/ir/loop_driver.h",
    "    if (p->op == Op::Arg) return usize(p->imm) < f.restrict_params.size() && f.restrict_params[p->imm] ? p : nullptr;\n",
    "    if (p->op == Op::Arg) return usize(p->imm) < f.restrict_params.size() && (f.restrict_params[p->imm] & 1) ? p : nullptr;\n",
)
patch(
    "src/ir/branches.cpp",
    """    auto refers = [&](const Inst* x) {
        return x->op == Op::Arg && usize(x->imm) < f.deref_params.size() && f.deref_params[x->imm];
    };
    auto compare_value = [&](const Inst* c) -> int {
        if (known.has(c) && known[c] >= 0) return known[c];
        if (null_facts && !f.deref_params.empty() && (c->op == Op::Eq || c->op == Op::Ne) && c->ops.size() == 2
            && c->ops[1]->is_const(0) && refers(c->ops[0]))
            return c->op == Op::Ne;""",
    """    auto refers = [&](const Inst* x) {
        return x->op == Op::Arg
            && ((usize(x->imm) < f.deref_params.size() && f.deref_params[x->imm])
                || (usize(x->imm) < f.restrict_params.size() && (f.restrict_params[x->imm] & 2)));
    };
    auto compare_value = [&](const Inst* c) -> int {
        if (known.has(c) && known[c] >= 0) return known[c];
        if (null_facts && (!f.deref_params.empty() || !f.restrict_params.empty()) && (c->op == Op::Eq || c->op == Op::Ne)
            && c->ops.size() == 2 && c->ops[1]->is_const(0) && refers(c->ops[0]))
            return c->op == Op::Ne;""",
)
patch(
    "src/ir/branches.cpp",
    "                if (!x->is_const() && x->op != Op::Add && x->op != Op::Sub && known_nonzero(x)) return c->op == Op::Ne;\n",
    "                if (!x->is_const() && x->op != Op::Add && x->op != Op::Sub && (known_nonzero(x) || (null_facts && refers(x)))) return c->op == Op::Ne;\n",
)

# 9. src/ir/pipeline.cpp: enable 2-4B small aggregate SROA under object_mode & scalarize_small_locals
patch(
    "src/ir/pipeline.cpp",
    """static bool has_small_allocas(const Function& f) {
    for (const Inst* i : f.blocks[0]->insts) {
        if (i->op == Op::Alloca ? i->imm > 4 && i->imm <= split_local_max : !i->is_const() && i->op != Op::Arg)
            return i->op == Op::Alloca;
    }
    return false;
}""",
    """static bool has_small_allocas(const Function& f) {
    for (const Inst* i : f.blocks[0]->insts) {
        if (i->op == Op::Alloca && i->imm >= 2 && i->imm <= split_local_max)
            return true;
    }
    return false;
}""",
)
patch(
    "src/ir/pipeline.cpp",
    "        if (i->op == Op::Alloca && i->imm >= 5 && i->imm <= split_local_max) {\n",
    "        if (i->op == Op::Alloca && i->imm >= 2 && i->imm <= split_local_max) {\n",
)
patch(
    "src/ir/pipeline.cpp",
    "    if (!sroa(f, {.vectors = false, .fields = true, .promote = copies}) && !copies) return false;\n",
    "    if (!sroa(f, {.vectors = false, .small = true, .fields = true, .promote = copies}) && !copies) return false;\n",
)
patch(
    "src/ir/pipeline.cpp",
    """        if (sroa(f)) {
            eliminate_dead_code(f);
            thread_constant_branches(f);
        }""",
    """        if (sroa(f)) {
            eliminate_dead_code(f);
            thread_constant_branches(f);
        }
        if (m.object_mode && sroa(f, {.vectors = false, .scalars = true, .small = true, .fields = true})) {
            eliminate_dead_code(f);
            thread_constant_branches(f);
        }""",
)

# 10. src/ir/memory.cpp: propagate vec_local_kind across local_base() & 16B/32B MemCopy chains (never V512!)
patch(
    "src/ir/memory.cpp",
    """        if ((i->op == Op::Load || i->op == Op::Store) && i->mem == Ty::V128 && i->ops[0]->op == Op::Alloca)
            vec_local_kind[i->ops[0]] = 1, any_v128 = true;
        else if ((i->op == Op::Load || i->op == Op::Store) && i->mem == Ty::V256 && i->ops[0]->op == Op::Alloca)
            vec_local_kind[i->ops[0]] = 2, any_wide = true;
        else if ((i->op == Op::Load || i->op == Op::Store) && i->mem == Ty::V512 && i->ops[0]->op == Op::Alloca)
            vec_local_kind[i->ops[0]] = 3, any_wide = true;
        else if (i->op == Op::MemCopy && i->align() == 16 && i->imm == 16)
            for (Inst* o : i->ops)
                if (o->op == Op::Alloca) vec_local_kind[o] = 1, any_v128 = true;
    }
    for (bool more = (any_v128 || any_wide) && !copy_blocks.empty(); more;) {
        more = false;
        for (Block* b : copy_blocks)
            for (const Inst* m : b->insts) {
                if (m->op != Op::MemCopy || (m->imm != 16 && m->imm != 32 && m->imm != 64)
                    || m->ops[0]->op != Op::Alloca || m->ops[1]->op != Op::Alloca)
                    continue;
                u8 vk = m->imm == 16 ? 1 : m->imm == 32 ? 2 : 3;
                u8 &d = vec_local_kind[m->ops[0]], &s = vec_local_kind[m->ops[1]];
                if ((d == vk) != (s == vk) && !(d && s)) d = s = vk, more = true, any_v128 |= vk == 1;
            }
    }""",
    """        if ((i->op == Op::Load || i->op == Op::Store) && i->mem == Ty::V128) {
            if (const Inst* a = local_base(i->ops[0])) vec_local_kind[a] = 1, any_v128 = true;
        } else if ((i->op == Op::Load || i->op == Op::Store) && i->mem == Ty::V256) {
            if (const Inst* a = local_base(i->ops[0])) vec_local_kind[a] = 2, any_wide = true;
        } else if ((i->op == Op::Load || i->op == Op::Store) && i->mem == Ty::V512 && i->ops[0]->op == Op::Alloca) {
            vec_local_kind[i->ops[0]] = 3, any_wide = true;
        } else if (i->op == Op::MemCopy && i->align() == 16 && i->imm == 16) {
            for (Inst* o : i->ops)
                if (const Inst* a = local_base(o)) vec_local_kind[a] = 1, any_v128 = true;
        }
    }
    for (bool more = (any_v128 || any_wide) && !copy_blocks.empty(); more;) {
        more = false;
        for (Block* b : copy_blocks)
            for (const Inst* m : b->insts) {
                if (m->op != Op::MemCopy || (m->imm != 16 && m->imm != 32))
                    continue;
                const Inst* da = local_base(m->ops[0]);
                const Inst* sa = local_base(m->ops[1]);
                if (!da || !sa) continue;
                u8 vk = m->imm == 16 ? 1 : 2;
                u8 &d = vec_local_kind[da], &s = vec_local_kind[sa];
                if ((d == vk) != (s == vk) && !(d && s)) d = s = vk, more = true, any_v128 |= vk == 1;
            }
    }""",
)
patch(
    "src/ir/memory.cpp",
    """            for (u8 vk = 1; vk <= 3; ++vk)
                if (m->imm == 8 << vk && m->align() < m->imm
                    && (vec_local_kind[m->ops[0]] == vk || vec_local_kind[m->ops[1]] == vk))
                    m->set_align(u64(m->imm));""",
    """            for (u8 vk = 1; vk <= 3; ++vk) {
                const Inst* da = vk <= 2 ? local_base(m->ops[0]) : (m->ops[0]->op == Op::Alloca ? m->ops[0] : nullptr);
                const Inst* sa = vk <= 2 ? local_base(m->ops[1]) : (m->ops[1]->op == Op::Alloca ? m->ops[1] : nullptr);
                if (m->imm == 8 << vk && m->align() < m->imm
                    && ((da && vec_local_kind[da] == vk) || (sa && vec_local_kind[sa] == vk)))
                    m->set_align(u64(m->imm));
            }""",
)

# 11. src/ir/constants.cpp: fold vector Op::Eq + readonly global vector loads
patch(
    "src/ir/constants.cpp",
    """            } else if (target_has_vec128_int && i->op == Op::VOp && !i->ops.empty()) {""",
    """            } else if (i->op == Op::Load && is_ivec_ty(i->ty) && i->mem == i->ty && !i->ops.empty()) {
                const Inst* ptr = i->ops[0];
                i64 off = 0;
                if (ptr->op == Op::Add && ptr->ops.size() == 2 && ptr->ops[1]->is_const()) {
                    off = ptr->ops[1]->imm;
                    ptr = ptr->ops[0];
                }
                if (ptr->op == Op::GlobalAddr && ptr->imm >= 0 && usize(ptr->imm) < m.globals.size()) {
                    const Global& g = m.globals[usize(ptr->imm)];
                    if (g.readonly && !g.is_extern && !g.zero && off >= 0 && u64(off) + size <= g.data.size()) {
                        std::memcpy(out, g.data.data() + off, size);
                        ok = true;
                    }
                }
            } else if (i->op == Op::Eq && i->ops.size() == 2
                       && is_ivec_ty(i->ops[0]->ty) && i->ops[0]->ty == i->ops[1]->ty
                       && known[i->ops[0]->id] >= 0 && known[i->ops[1]->id] >= 0) {
                u32 w = ty_size(i->mem);
                if (w == 1 || w == 2 || w == 4 || w == 8) {
                    const u8* a = bytes.data() + known[i->ops[0]->id];
                    const u8* b = bytes.data() + known[i->ops[1]->id];
                    for (u32 off = 0; off < size; off += w) {
                        u8 fill = std::memcmp(a + off, b + off, w) == 0 ? 0xFF : 0x00;
                        std::memset(out + off, fill, w);
                    }
                    ok = true;
                }
            } else if (target_has_vec128_int && i->op == Op::VOp && !i->ops.empty()) {""",
)

# 12. src/ir/pipeline.cpp: multi-round fold_vector_constants + simplify + branch threading
#     both early and after promote_vector_buffers/LVN.
patch(
    "src/ir/pipeline.cpp",
    """        if (GATED(any_inst(f, [](const Inst* i) { return is_ivec_ty(i->ty); }), fold_vector_constants(m, f)))
            eliminate_dead_code(f);""",
    """        for (int vc = 0; vc < 3 && GATED(any_inst(f, [](const Inst* i) { return is_ivec_ty(i->ty); }), fold_vector_constants(m, f)); ++vc) {
            simplify(f);
            eliminate_dead_code(f);
            if (thread_constant_branches(f)) simplify_cfg(f);
        }""",
)
patch(
    "src/ir/pipeline.cpp",
    """        if (sroa(f, {.scalars = promote_vector_buffers(f)})) {
            eliminate_dead_code(f);
            local_value_numbering(m, f);
        }""",
    """        if (sroa(f, {.scalars = promote_vector_buffers(f)})) {
            eliminate_dead_code(f);
            local_value_numbering(m, f);
        }
        if (m.object_mode) {
            for (int vc = 0; vc < 3 && GATED(any_inst(f, [](const Inst* i) { return is_ivec_ty(i->ty); }), fold_vector_constants(m, f)); ++vc) {
                simplify(f);
                eliminate_dead_code(f);
                if (thread_constant_branches(f)) simplify_cfg(f);
            }
        }""",
)

# 13. src/ir/mem2reg.cpp: promote narrow I8/I16 allocas mixed with I32 values
patch(
    "src/ir/mem2reg.cpp",
    """                if (!fine && punnable(i->mem, vt) && punnable(sl[s].mem, sl[s].val)) {
                    fine = true;
                    sl[s].punned |= pun_int(sl[s].mem) == pun_int(i->mem) ? 1 : 2;
                }""",
    """                if (!fine && punnable(i->mem, vt) && punnable(sl[s].mem, sl[s].val)) {
                    fine = true;
                    sl[s].punned |= pun_int(sl[s].mem) == pun_int(i->mem) ? 1 : 2;
                } else if (!fine && (i->mem == Ty::I8 || i->mem == Ty::I16) && sl[s].mem == i->mem
                           && (vt == Ty::I8 || vt == Ty::I16 || vt == Ty::I32)
                           && (sl[s].val == Ty::I8 || sl[s].val == Ty::I16 || sl[s].val == Ty::I32)) {
                    fine = true;
                    sl[s].punned |= 4;
                }""",
)
patch(
    "src/ir/mem2reg.cpp",
    """    for (usize k = 0; k < allocas.size(); ++k)
        if (Slot& a = sl[k]; a.punned) a.val = a.mem = a.punned & 2 ? (a.wide8 ? Ty::I64 : Ty::I32) : pun_int(a.mem);
    for (int pass = 0; pass < 2 && !narrow.empty(); ++pass)
        for (Inst* i : narrow) {
            i32 s = slot_of[i->ops[0]->id];
            if (s < 0 || !sl[s].ok) continue;""",
    """    for (usize k = 0; k < allocas.size(); ++k)
        if (Slot& a = sl[k]; a.punned) {
            if (a.punned & 4) a.val = Ty::I32;
            else a.val = a.mem = a.punned & 2 ? (a.wide8 ? Ty::I64 : Ty::I32) : pun_int(a.mem);
        }
    for (int pass = 0; pass < 2 && !narrow.empty(); ++pass)
        for (Inst* i : narrow) {
            i32 s = slot_of[i->ops[0]->id];
            if (s < 0 || !sl[s].ok || (sl[s].punned & 4)) continue;""",
)
patch(
    "src/ir/mem2reg.cpp",
    """                    Inst* v = cur[p];
                    bool mixed = sl[slot_of[i->ops[0]->id]].punned & 2;
                    if (mixed && ty_size(i->mem) < ty_size(v->ty)) v = convert(i, Op::Trunc, Ty::I32, v);
                    if (i->ty != v->ty) {
                        v = convert(i, Op::Bitcast, i->mem, v);
                        if (i->mem == Ty::F32) v = convert(i, Op::FExt, Ty::F64, v);
                    }""",
    """                    Inst* v = cur[p];
                    if (sl[slot_of[i->ops[0]->id]].punned & 4) {
                        if (i->ty == Ty::I32 && i->mem_signed)
                            v = convert(i, i->mem == Ty::I8 ? Op::SExt8 : Op::SExt16, Ty::I32, v);
                        else if (i->ty != v->ty)
                            v = convert(i, i->mem == Ty::I8 ? Op::ZExt8 : Op::ZExt16, i->ty, v);
                    } else {
                        bool mixed = sl[slot_of[i->ops[0]->id]].punned & 2;
                        if (mixed && ty_size(i->mem) < ty_size(v->ty)) v = convert(i, Op::Trunc, Ty::I32, v);
                        if (i->ty != v->ty) {
                            v = convert(i, Op::Bitcast, i->mem, v);
                            if (i->mem == Ty::F32) v = convert(i, Op::FExt, Ty::F64, v);
                        }
                    }""",
)
patch(
    "src/ir/mem2reg.cpp",
    """                    if (!i->lifetime && v->ty != st) {""",
    """                    if (!i->lifetime && (sl[slot].punned & 4)) {
                        v = convert(i, i->mem == Ty::I8 ? Op::ZExt8 : Op::ZExt16, Ty::I32, v);
                    } else if (!i->lifetime && v->ty != st) {""",
)

# 14. src/ir/inline.cpp: modestly raise inline_limit under object_mode for medium Rust helpers
patch(
    "src/ir/inline.cpp",
    "    constexpr u32 inline_limit = 60;\n",
    "    const u32 inline_limit = m.object_mode ? 95u : 60u;\n",
)
patch(
    "src/ir/inline.cpp",
    "    constexpr u32 hinted_limit = 120;\n",
    "    const u32 hinted_limit = m.object_mode ? 180u : 120u;\n",
)

patch(
    "src/ir/pipeline.cpp",
    "            if (full && lower_builtin_calls(m, f)) simplify(f);\n",
    """            if (full && lower_builtin_calls(m, f)) {
                if (expand_small_mem_copies(f)) {
                    canonicalize_constants(f);
                    sroa(f, {.vectors = false, .scalars = true, .small = true, .fields = true});
                }
                simplify(f);
            }
""",
)

# 15. Round 3: unconditional post-simplify_rounds lower_builtin_calls + expand_small_mem_copies + sroa
#     so constant-length memcpy/memset/memmove exposed by inlining+SROA are lowered even when full==false.
patch(
    "src/ir/pipeline.cpp",
    """        simplify_rounds(f, 4, false);
        if (GATED(loops, fold_loop_bound_compares(f))) clean();""",
    """        simplify_rounds(f, 4, false);
        if (m.object_mode && lower_builtin_calls(m, f)) {
            if (expand_small_mem_copies(f)) {
                canonicalize_constants(f);
                sroa(f, {.vectors = false, .scalars = true, .small = true, .fields = true});
            }
            simplify(f);
            eliminate_dead_code(f);
        }
        if (GATED(loops, fold_loop_bound_compares(f))) clean();""",
)

# 17. Round 3: inductive nonnull propagation in fold_dominated_branches under null_facts.
patch(
    "src/ir/branches.cpp",
    """    Vec<Frame> st;
    st.push_back({f.blocks[0], 0, nullptr});""",
    """    if (null_facts && f.next_id > 0) {
        nonnull.assign(usize(f.next_id), 0);
        auto mark_nn = [&](Inst* x) {
            if (!x || x->id < 0 || usize(x->id) >= nonnull.size() || nonnull[usize(x->id)]) return false;
            nonnull[usize(x->id)] = 1;
            nonnull_list.push_back(x);
            return true;
        };
        auto is_nn = [&](const Inst* x) {
            return x && x->id >= 0 && usize(x->id) < nonnull.size() && nonnull[usize(x->id)] != 0;
        };
        auto unwraps_to = [&](const Inst* start, const Inst* target) {
            const Inst* cur = start;
            for (int step = 0; step < 4 && cur; ++step) {
                if (cur == target) return true;
                if (cur->op == Op::Copy && !cur->ops.empty()) cur = cur->ops[0];
                else if (cur->op == Op::Add && cur->inbounds && cur->ops.size() == 2) {
                    if (cur->ops[1]->is_const()) cur = cur->ops[0];
                    else if (cur->ops[0]->is_const()) cur = cur->ops[1];
                    else return false;
                } else return false;
            }
            return cur == target;
        };
        for (Block* b : f.blocks)
            for (Inst* i : b->insts)
                if (i->op == Op::Alloca || i->op == Op::GlobalAddr || i->op == Op::StrAddr || refers(i))
                    mark_nn(i);
        for (int pass = 0; pass < 4; ++pass) {
            bool more = false;
            for (Block* b : f.blocks) {
                for (Inst* i : b->insts) {
                    if (i->ty != Ty::I64 || is_nn(i)) continue;
                    if ((i->op == Op::Copy || i->op == Op::Bitcast) && !i->ops.empty() && is_nn(i->ops[0])) {
                        more |= mark_nn(i);
                    } else if (i->op == Op::Add && i->inbounds && i->ops.size() == 2
                               && (is_nn(i->ops[0]) || is_nn(i->ops[1]))) {
                        more |= mark_nn(i);
                    } else if (i->op == Op::Select && i->ops.size() == 3
                               && is_nn(i->ops[1]) && is_nn(i->ops[2])) {
                        more |= mark_nn(i);
                    } else if (i->op == Op::Phi && !i->ops.empty()) {
                        bool any_nn = false, all_ok = true;
                        for (const Inst* o : i->ops) {
                            if (is_nn(o)) any_nn = true;
                            else if (!unwraps_to(o, i)) { all_ok = false; break; }
                        }
                        if (any_nn && all_ok) more |= mark_nn(i);
                    }
                }
            }
            if (!more) break;
        }
    }
    Vec<Frame> st;
    st.push_back({f.blocks[0], 0, nullptr});""",
)

# 18. v0.3.1: general counted-loop rotation reusing FTLC's existing rotate_loop()
#     so top-tested Rust `for i in 0..N` loops become bottom-tested self-loops for LanesVectorizer.
patch(
    "src/ir/passes.h",
    "bool eliminate_tail_recursion(Function& f);\n",
    "bool eliminate_tail_recursion(Function& f);\nbool rotate_counted_loops(Function& f);\n",
)
patch(
    "src/ir/tailrec.cpp",
    """bool eliminate_tail_recursion(Function& f) {""",
    """bool rotate_counted_loops(Function& f) {
    bool changed = false;
    compute_rpo(f);
    compute_dominators(f);
    const usize nb = f.blocks.size();
    for (usize bi = 0; bi < nb; ++bi) {
        Block* h = f.blocks[bi];
        if (h->preds.size() != 2 || h->succs.size() != 2) continue;
        Inst* term = h->terminator();
        if (!term || term->op != Op::CondBr) continue;
        bool d0 = dominates(h, h->preds[0]);
        bool d1 = dominates(h, h->preds[1]);
        if (d0 == d1) continue;
        Block* l = d0 ? h->preds[0] : h->preds[1];
        if (l == h || l->succs.size() != 1 || l->succs[0] != h) continue;
        if (!l->terminator() || l->terminator()->op != Op::Br) continue;
        bool s0_dom = (h->succs[0]->rpo > h->rpo) && dominates(h->succs[0], l);
        bool s1_dom = (h->succs[1]->rpo > h->rpo) && dominates(h->succs[1], l);
        if (s0_dom == s1_dom) continue;
        int body_side = s0_dom ? 0 : 1;
        Block* body = h->succs[body_side];
        Block* exit_b = h->succs[1 - body_side];
        if (body == h || exit_b == h || body == exit_b) continue;
        if (body->preds.size() != 1 || body->count_leading(Op::Phi) != 0) continue;
        if (body->insts.size() > 120) continue;
        // Pre-check rotate_loop's header guard before modifying CFG edges.
        usize work = 0;
        bool hdr_ok = true;
        for (const Inst* i : h->insts) {
            if (i == term || (i->ops.empty() && is_pure(i->op))) continue;
            if (i->op != Op::Phi && (!is_int_alu(i->op) || ++work > 4)) {
                hdr_ok = false;
                break;
            }
        }
        if (!hdr_ok) continue;
        // Normalize h->preds[0] = pre, h->preds[1] = latch (rotate_loop precondition).
        if (d0) {
            Block* p0 = h->preds[0];
            Block* p1 = h->preds[1];
            h->preds = {p1, p0};
            for (Inst* phi : h->phis()) {
                if (phi->ops.size() == 2) std::swap(phi->ops[0], phi->ops[1]);
            }
        }
        // If exit_b is shared or has phis, split h -> exit_b with an empty stub block.
        if (exit_b->preds.size() != 1 || exit_b->count_leading(Op::Phi) != 0) {
            Block* stub = f.new_block();
            IRBuilder(f, stub).make(Op::Br, Ty::None);
            stub->preds = {h};
            stub->succs = {exit_b};
            h->succs.set(usize(1 - body_side), stub);
            exit_b->preds.replace(h, stub);
        }
        rotate_loop(f, h);
        if (h->preds.size() == 1) {
            changed = true;
            compute_rpo(f);
            compute_dominators(f);
        }
    }
    return changed;
}

bool eliminate_tail_recursion(Function& f) {""",
)
patch(
    "src/ir/pipeline.cpp",
    """        if (GATED(loops, count_up_loops(f))) {""",
    """        if (m.object_mode && GATED(loops, rotate_counted_loops(f))) {
            simplify(f);
            fold_constant_branches(f);
            simplify_cfg(f);
            eliminate_dead_code(f);
            checked_dominance(f, "rotate");
        }
        if (GATED(loops, count_up_loops(f))) {""",
)

# 19. v0.3.2: SysV AMD64 extern "C" stack ByVal ABI (bit 2 = 4 in restrict_params, zero sizeof(Function) growth).
#     Indirect calls carry stack masks via per-mask sentinel Function*s (never touching Inst::imm, which aliases Inst::callee).
patch(
    "src/arch/x64/codegen.cpp",
    """    bool is_got_addr(const Inst* i) const {
        if (i->op != Op::GlobalAddr || i->imm < 0) return false;
        const IR::Global& g = mod_.globals[i->imm];
        return g.is_extern || g.func_target != nullptr;
    }""",
    """    bool is_got_addr(const Inst* i) const {
        if (i->op != Op::GlobalAddr || i->imm < 0) return false;
        const IR::Global& g = mod_.globals[i->imm];
        return g.is_extern || g.func_target != nullptr;
    }
    static bool is_stack_param(const Function& f, usize k) {
        return k < f.restrict_params.size() && (f.restrict_params[k] & 4) != 0;
    }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    "        for (int gi = 0, fi = 0; Ty t : f_.params) param_reg_.push_back(next_arg_reg(sse_arg(t), gi, fi));\n",
    """        for (int gi = 0, fi = 0; param_reg_.size() < f_.params.size(); ) {
            usize k = param_reg_.size();
            if (is_stack_param(f_, k)) param_reg_.push_back(NoReg);
            else param_reg_.push_back(next_arg_reg(sse_arg(f_.params[k]), gi, fi));
        }
""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    static bool has_stack_args(const Inst* call) {
        if (call->ops.size() <= 6) return false;
        int gi = 0, fi = 0;
        for (const Inst* o : call->ops) ++(sse_arg(o->ty) ? fi : gi);
        return gi > 6 || fi > 8;
    }""",
    """    static bool has_stack_args(const Inst* call) {
        usize start_k = (call->callee && call->callee->is_indirect_sentinel) ? 1 : 0;
        int gi = 0, fi = 0;
        for (usize k = start_k; k < call->ops.size(); ++k) {
            if (call->callee && is_stack_param(*call->callee, k)) return true;
            ++(sse_arg(call->ops[k]->ty) ? fi : gi);
        }
        return gi > 6 || fi > 8;
    }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        if (i->op == Op::Call) {
            int gi = 0, fi = 0;
            for (Inst* o : i->ops) {
                i32 r = next_arg_reg(sse_arg(o->ty), gi, fi);
                if (r >= 0 && !skip_[o->id] && intervals_[o->id].fixed_hint < 0)
                    intervals_[o->id].fixed_hint = i8(r);
            }
        }""",
    """        if (i->op == Op::Call) {
            int gi = 0, fi = 0;
            usize start_k = (i->callee && i->callee->is_indirect_sentinel) ? 1 : 0;
            for (usize k = start_k; k < i->ops.size(); ++k) {
                if (i->callee && is_stack_param(*i->callee, k)) continue;
                Inst* o = i->ops[k];
                i32 r = next_arg_reg(sse_arg(o->ty), gi, fi);
                if (r >= 0 && !skip_[o->id] && intervals_[o->id].fixed_hint < 0)
                    intervals_[o->id].fixed_hint = i8(r);
            }
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        for (i64 k = 0; k < i64(f_.params.size()); ++k) {
            bool fp = sse_arg(f_.params[k]);
            Reg src = next_arg_reg(fp, gi, fi);""",
    """        for (i64 k = 0; k < i64(f_.params.size()); ++k) {
            bool fp = sse_arg(f_.params[k]);
            Reg src = is_stack_param(f_, usize(k)) ? NoReg : next_arg_reg(fp, gi, fi);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """                    for (usize k = 1; k < i->ops.size(); ++k) {
                        Inst* o = i->ops[k];
                        if (Reg r = next_arg_reg(sse_arg(o->ty), gi, fi); r != NoReg) moves.push_back({r, o});
                        else stack_args.push_back(o);
                    }""",
    """                    for (usize k = 1; k < i->ops.size(); ++k) {
                        Inst* o = i->ops[k];
                        if (i->callee && is_stack_param(*i->callee, k)) stack_args.push_back(o);
                        else if (Reg r = next_arg_reg(sse_arg(o->ty), gi, fi); r != NoReg) moves.push_back({r, o});
                        else stack_args.push_back(o);
                    }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """                Vec<Inst*> stack_args;
                int gi = 0, fi = 0;
                for (Inst* o : i->ops) {
                    if (Reg r = next_arg_reg(sse_arg(o->ty), gi, fi); r != NoReg) moves.push_back({r, o});
                    else stack_args.push_back(o);
                }""",
    """                Vec<Inst*> stack_args;
                int gi = 0, fi = 0;
                for (usize k = 0; k < i->ops.size(); ++k) {
                    Inst* o = i->ops[k];
                    if (i->callee && is_stack_param(*i->callee, k)) stack_args.push_back(o);
                    else if (Reg r = next_arg_reg(sse_arg(o->ty), gi, fi); r != NoReg) moves.push_back({r, o});
                    else stack_args.push_back(o);
                }""",
)

# 20. v0.3.2: Fix narrow (I32) constant-folding for signed Op::Sar, Op::SDiv, and Op::SRem in src/ir/util.h
#     (previously shifted/divided zero-extended 64-bit value, breaking f32::total_cmp on negative NaNs at -O3).
patch(
    "src/ir/util.h",
    """        case Op::Sar: r = x >> sh; return true;
        case Op::Rotl: r = sh ? i64(ux << sh | ux >> ((wide ? 64 : 32) - sh)) : x; return true;
        case Op::SDiv:
        case Op::SRem:
            if (y == 0 || y == -1) return false;
            r = op == Op::SDiv ? x / y : x % y;
            return true;""",
    """        case Op::Sar: r = wide ? (x >> sh) : i64(i32(x) >> sh); return true;
        case Op::Rotl: r = sh ? i64(ux << sh | ux >> ((wide ? 64 : 32) - sh)) : x; return true;
        case Op::SDiv:
        case Op::SRem: {
            i64 sx = wide ? x : i32(x), sy = wide ? y : i32(y);
            if (sy == 0 || sy == -1) return false;
            r = op == Op::SDiv ? sx / sy : sx % sy;
            return true;
        }""",
)

# 21. v0.4.0: DWARF debug lines, decoupled unwind_tables CFI, stack_bytes CFI fix,
#     and zero-sizeof(Inst)-growth Itanium EH invoke / landing-pad support.
# 21a. New AsmOp variants for invoke edge markers & landing-pad exception pointer capture.
patch(
    "src/support/common.h",
    """    Trap,          Isb,           Nop,           A64Word,       ClearCache,""",
    """    Trap,          Isb,           Nop,           A64Word,       ClearCache,
    EhEdgeCheck,   EhExcPtr,""",
)

# 21b. Side-map EhEdge on IR::Function (sizeof(Inst)==64, sizeof(Block)==128, sizeof(Function)==504 untouched).
patch(
    "src/ir/ir.h",
    """    ThinVec<u32> lines;
    Vec<DebugVar> debug_vars;""",
    """    ThinVec<u32> lines;
    Vec<DebugVar> debug_vars;""",
)
patch(
    "src/ir/ir.h",
    """[[nodiscard]] inline bool has_musttail(const Function& f) {
    return std::atomic_ref<bool>(musttail_marked).load(std::memory_order_relaxed) && musttail_of(f);
}""",
    """[[nodiscard]] inline bool has_musttail(const Function& f) {
    return std::atomic_ref<bool>(musttail_marked).load(std::memory_order_relaxed) && musttail_of(f);
}
struct EhEdge {
    Inst* call;
    Block* landing;
    u8 kind; // 0 = cleanup, 1 = catch_all, 2 = terminate
};
extern bool eh_edges_marked;
[[nodiscard]] Vec<EhEdge>* eh_edges_of(const Function& f, bool make = false);
void clear_eh_edges(const Function& f);
bool take_eh_call(const Function& f, const Inst* c, EhEdge& out);
[[nodiscard]] inline bool has_eh_edges(const Function& f) {
    return std::atomic_ref<bool>(eh_edges_marked).load(std::memory_order_relaxed) && eh_edges_of(f);
}
[[nodiscard]] inline bool has_eh_call(const Function& f, const Inst* c) {
    if (!has_eh_edges(f)) return false;
    const Vec<EhEdge>* v = eh_edges_of(f);
    if (!v) return false;
    for (const EhEdge& e : *v)
        if (e.call == c) return true;
    return false;
}""",
)
patch(
    "src/ir/cfg.cpp",
    """    return ((*musttail_lists)[&f] = std::make_unique<ThinVec<MustTail>>()).get();
}""",
    """    return ((*musttail_lists)[&f] = std::make_unique<ThinVec<MustTail>>()).get();
}

bool eh_edges_marked = false;
static UnorderedMap<const Function*, Unique<Vec<EhEdge>>>* eh_edge_lists = nullptr;
static Mutex eh_edge_mu;
Vec<EhEdge>* eh_edges_of(const Function& f, bool make) {
    std::lock_guard<Mutex> lock(eh_edge_mu);
    if (!eh_edge_lists) {
        if (!make) return nullptr;
        eh_edge_lists = new UnorderedMap<const Function*, Unique<Vec<EhEdge>>>;
    }
    auto it = eh_edge_lists->find(&f);
    if (it != eh_edge_lists->end()) return it->second.get();
    if (!make) return nullptr;
    std::atomic_ref<bool>(eh_edges_marked).store(true, std::memory_order_relaxed);
    return ((*eh_edge_lists)[&f] = std::make_unique<Vec<EhEdge>>()).get();
}
void clear_eh_edges(const Function& f) {
    std::lock_guard<Mutex> lock(eh_edge_mu);
    if (eh_edge_lists) eh_edge_lists->erase(&f);
}
bool take_eh_call(const Function& f, const Inst* c, EhEdge& out) {
    std::lock_guard<Mutex> lock(eh_edge_mu);
    if (!eh_edge_lists) return false;
    auto it = eh_edge_lists->find(&f);
    if (it == eh_edge_lists->end()) return false;
    Vec<EhEdge>& v = *it->second;
    bool found = false;
    usize w = 0;
    for (usize k = 0; k < v.size(); ++k) {
        if (v[k].call == c) {
            if (!found) {
                out = v[k];
                found = true;
            }
        } else {
            v[w++] = v[k];
        }
    }
    v.resize(w);
    if (v.empty()) eh_edge_lists->erase(it);
    return found;
}""",
)

# 21c. Do not inline callees with EH edges; propagate parent invoke edges when inlining
#      has_eh_edges(g) == false callees through invoke call sites.
patch(
    "src/ir/inline.cpp",
    """static bool may_copy_body(const Function& g) {
    return !(g.attrs & FnAttr::NoInline);
}""",
    """static bool is_eh_leaf(const Function& g) {
    for (const Block* b : g.blocks)
        for (const Inst* i : b->insts)
            if (i->op == Op::Call) return false;
    return true;
}
static bool may_copy_body(const Function& g) {
    return !(g.attrs & FnAttr::NoInline) && !has_eh_edges(g);
}""",
)
patch(
    "src/ir/inline.cpp",
    """    if (call->ops.size() < g->params.size() || call->musttail) return false;""",
    """    if (call->ops.size() < g->params.size() || call->musttail) return false;
    if (caller && has_eh_call(*caller, call)) {
        if (caller == g) return false;
        if (!is_eh_leaf(*g)) {
            Block* cb = call->block;
            Inst* term = cb->terminator();
            if (!term || term->op != Op::CondBr || cb->succs.size() != 2
                || term->ops[0]->op != Op::Syscall || asm_kind(term->ops[0]) != AsmOp::EhEdgeCheck
                || cb->succs[0]->count_leading(Op::Phi) != 0)
                return false;
        }
    }""",
)
patch(
    "src/ir/inline.cpp",
    """        if (find_call_hi(call)) return false;""",
    """        if (find_call_hi(call)) return false;
        if (has_eh_call(f_, call)) return false;""",
)
patch(
    "src/ir/inline.cpp",
    """        if (Facts::on) [[unlikely]] Facts::inlined(f_, g, call);
        if (splice && inline_straight(call)) return;""",
    """        if (Facts::on) [[unlikely]] Facts::inlined(f_, g, call);
        EhEdge parent_eh{};
        bool had_eh = take_eh_call(f_, call, parent_eh);
        if (had_eh) {
            Block* cb = call->block;
            Inst* term = cb->terminator();
            if (term && term->op == Op::CondBr && cb->succs.size() == 2
                && term->ops[0]->op == Op::Syscall && asm_kind(term->ops[0]) == AsmOp::EhEdgeCheck) {
                Block* lp = cb->succs[0];
                Block* ok = cb->succs[1];
                parent_eh.landing = lp;
                if (lp->count_leading(Op::Phi) == 0) {
                    Inst* chk = term->ops[0];
                    term->op = Op::Br;
                    term->ops.clear();
                    cb->succs = {ok};
                    if (auto it = find(lp->preds, cb); it != lp->preds.end()) lp->preds.erase(it);
                    if (chk->block == cb) cb->erase_at(cb->index_of(chk));
                }
            }
        }
        if (splice && (!had_eh || is_eh_leaf(g)) && inline_straight(call)) return;""",
)
patch(
    "src/ir/inline.cpp",
    """        if (Inst* hi = find_call_hi(call)) {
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
        }""",
    """        for (Inst* hi : find_all_call_hi(call)) {
            usize ridx = hi->imm == -1 ? 0 : (hi->imm == 0 ? 1 : usize(hi->imm));
            if (gi.back()->ops.size() > ridx) {
                repl_.set(hi, vmap[gi.back()->ops[ridx]->id]);
            } else {
                Inst* z = f_.new_inst((hi->ty == Ty::F32 || hi->ty == Ty::F64) ? Op::FConst : Op::Const, hi->ty);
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
        }""",
)
patch(
    "src/ir/inline.cpp",
    """        struct RetSite { Block* b; Inst* lo; Inst* hi; };
        Vec<RetSite> rets;""",
    """        struct RetSite { Block* b; Inst* vals[4] = {}; u8 n = 0; };
        Vec<RetSite> rets;
        Vec<Inst*> cloned_calls;""",
)
patch(
    "src/ir/inline.cpp",
    """                if (gi->op == Op::Ret) {
                    rets.push_back({nb, gi->ops.empty() ? nullptr : gi->ops[0], gi->ops.size() >= 2 ? gi->ops[1] : nullptr});
                    ni->op = Op::Br;
                    ni->ty = Ty::None;
                    ni->ops.clear();
                }""",
    """                if (gi->op == Op::Ret) {
                    RetSite rs;
                    rs.b = nb;
                    rs.n = u8(std::min<usize>(gi->ops.size(), 4));
                    for (u8 ri = 0; ri < rs.n; ++ri) rs.vals[ri] = gi->ops[ri];
                    rets.push_back(rs);
                    ni->op = Op::Br;
                    ni->ty = Ty::None;
                    ni->ops.clear();
                }""",
)
patch(
    "src/ir/inline.cpp",
    """        Inst* hi = find_call_hi(call);
        Block* b = call->block;""",
    """        Vec<Inst*> his = find_all_call_hi(call);
        Block* b = call->block;""",
)
patch(
    "src/ir/inline.cpp",
    """        if (hi) hi->block->erase_at(hi->block->index_of(hi));""",
    """        for (Inst* hi : his) hi->block->erase_at(hi->block->index_of(hi));""",
)
patch(
    "src/ir/inline.cpp",
    """            if (rets.size() == 1) {
                result = vmap[rets[0].lo];
            } else if (rets.empty()) {
                result = f_.new_inst(call->ty == Ty::F64 ? Op::FConst : Op::Const, call->ty);
                cont->insert_at(0, result);
            } else {
                result = f_.new_inst(Op::Phi, call->ty);
                for (auto& r : rets) result->ops.push_back(vmap[r.lo]);
                cont->insert_at(0, result);
            }""",
    """            if (rets.size() == 1) {
                result = vmap[rets[0].vals[0]];
            } else if (rets.empty()) {
                result = f_.new_inst((call->ty == Ty::F32 || call->ty == Ty::F64) ? Op::FConst : Op::Const, call->ty);
                cont->insert_at(0, result);
            } else {
                result = f_.new_inst(Op::Phi, call->ty);
                for (auto& r : rets) result->ops.push_back(vmap[r.vals[0]]);
                cont->insert_at(0, result);
            }""",
)
patch(
    "src/ir/inline.cpp",
    """        if (hi) {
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
    """        for (Inst* hi : his) {
            usize ridx = hi->imm == -1 ? 0 : (hi->imm == 0 ? 1 : usize(hi->imm));
            Inst* hi_res = nullptr;
            bool any_hi = ridx < 4 && std::any_of(rets.begin(), rets.end(), [&](const RetSite& r) { return r.vals[ridx] != nullptr; });
            if (rets.size() == 1 && ridx < 4 && rets[0].vals[ridx]) {
                hi_res = vmap[rets[0].vals[ridx]];
            } else if (rets.empty() || !any_hi) {
                hi_res = f_.new_inst((hi->ty == Ty::F32 || hi->ty == Ty::F64) ? Op::FConst : Op::Const, hi->ty);
                cont->insert_at(0, hi_res);
            } else {
                hi_res = f_.new_inst(Op::Phi, hi->ty);
                for (auto& r : rets) {
                    Inst* rv = (ridx < 4 && r.vals[ridx]) ? vmap[r.vals[ridx]] : nullptr;
                    if (!rv) {
                        rv = f_.new_inst((hi->ty == Ty::F32 || hi->ty == Ty::F64) ? Op::FConst : Op::Const, hi->ty);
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
    """    Inst* find_call_hi(Inst* call) const {
        if (!f_.has_call_hi) return nullptr;
        for (Inst* u : call->block->insts)
            if (u->op == Op::CallHi && !u->ops.empty() && u->ops[0] == call) return u;
        for (Block* blk : f_.blocks)
            if (blk != call->block)
                for (Inst* u : blk->insts)
                    if (u->op == Op::CallHi && !u->ops.empty() && u->ops[0] == call) return u;
        return nullptr;
    }""",
    """    Vec<Inst*> find_all_call_hi(Inst* call) const {
        Vec<Inst*> out;
        if (!f_.has_call_hi) return out;
        for (Inst* u : call->block->insts)
            if (u->op == Op::CallHi && !u->ops.empty() && u->ops[0] == call) out.push_back(u);
        for (Block* blk : f_.blocks)
            if (blk != call->block)
                for (Inst* u : blk->insts)
                    if (u->op == Op::CallHi && !u->ops.empty() && u->ops[0] == call) out.push_back(u);
        return out;
    }
    Inst* find_call_hi(Inst* call) const {
        auto v = find_all_call_hi(call);
        return v.empty() ? nullptr : v[0];
    }""",
)
patch(
    "src/ir/ir.h",
    """    bool object_mode = false;""",
    """    bool object_mode = false;
    bool a64_lse = false;""",
)
patch(
    "src/backend/funcalloc.h",
    """inline void place_call_hi_insts(Function& f) {
    if (!f.has_call_hi) return;
    for (Block* b : f.blocks)
        for (usize k = 1; k < b->insts.size(); ++k) {
            Inst* h = b->insts[k];
            if (h->op != Op::CallHi || b->insts[k - 1] == h->ops[0]) continue;
            usize c = k;
            while (c-- > 0 && b->insts[c] != h->ops[0]) {}
            if (c >= k) fatal("internal: a call's second result outside the call's block in {}", f.name);
            b->edit_insts([&](Vec<Inst*>& v) {
                std::rotate(v.begin() + (c + 1), v.begin() + k,
                            v.begin() + (k + 1));
            });
        }
}""",
    """inline void place_call_hi_insts(Function& f) {
    if (!f.has_call_hi) return;
    Vec<Pair<Block*, Inst*>> his;
    for (Block* b : f.blocks)
        for (Inst* i : b->insts)
            if (i->op == Op::CallHi && !i->ops.empty()) his.push_back({b, i});
    for (auto [b, hi] : his) {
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
                    usize p = k;
                    while (p > ci && b->insts[p - 1]->op == Op::CallHi && !b->insts[p - 1]->ops.empty()
                           && b->insts[p - 1]->ops[0] == call)
                        --p;
                    if (p != ci + 1) {
                        b->edit_insts([&](Vec<Inst*>& v) {
                            v.erase(v.begin() + k);
                            v.insert(v.begin() + ci + 1, hi);
                        });
                    }
                } else if (k < ci) {
                    b->edit_insts([&](Vec<Inst*>& v) {
                        v.erase(v.begin() + k);
                        v.insert(v.begin() + ci, hi);
                    });
                }
            }
        }
    }
}""",
)
patch(
    "src/ir/inline.cpp",
    """                nb->append(ni);
            }
        }
        if (!f_.lines.empty()) [[unlikely]]""",
    """                if (had_eh && ni->op == Op::Call) cloned_calls.push_back(ni);
                nb->append(ni);
            }
        }
        if (!f_.lines.empty()) [[unlikely]]""",
)
patch(
    "src/ir/inline.cpp",
    """            repl_.set(hi, hi_res);
        }""",
    """            repl_.set(hi, hi_res);
        }
        if (had_eh && parent_eh.landing && !cloned_calls.empty()) {
            for (Inst* nc : cloned_calls) {
                Block* nb = nc->block;
                auto pos = find(nb->insts, nc);
                if (pos == nb->insts.end()) continue;
                auto split_after = pos + 1;
                while (split_after != nb->insts.end() && (*split_after)->op == Op::CallHi
                       && !(*split_after)->ops.empty() && (*split_after)->ops[0] == nc)
                    ++split_after;
                Block* after = f_.new_block();
                after->count = nb->count;
                after->cold = nb->cold;
                after->hint_cold = nb->hint_cold;
                after->in_handler = nb->in_handler;
                after->dispatch = nb->dispatch;
                usize split_idx = usize(split_after - nb->insts.begin());
                after->set_insts(Vec<Inst*>(split_after, nb->insts.end()));
                for (Inst* mv : after->insts) mv->block = after;
                nb->erase_range(split_idx, nb->insts.size() - split_idx);
                after->succs = nb->succs;
                for (Block* sx : after->succs) sx->preds.replace(nb, after);
                Inst* chk = f_.new_inst(Op::Syscall, Ty::I32);
                chk->imm = asm_imm(AsmOp::EhEdgeCheck);
                chk->boolean = true;
                nb->append(chk);
                Inst* br = f_.new_inst(Op::CondBr, Ty::None);
                br->ops.push_back(chk);
                nb->append(br);
                nb->succs = {parent_eh.landing, after};
                parent_eh.landing->preds.push_back(nb);
                after->preds = {nb};
                eh_edges_of(f_, true)->push_back({nc, parent_eh.landing, parent_eh.kind});
            }
        }""",
)
patch(
    "src/ir/jumpthread.cpp",
    """            if (never_returns(i->callee)) break;""",
    """            if (never_returns(i->callee) && !has_eh_call(f, i)) break;""",
)
patch(
    "src/ir/jumpthread.cpp",
    """                        if (never_returns(i->callee)) {
                            ends = true;
                            break;
                        }""",
    """                        if (never_returns(i->callee) && !has_eh_call(f, i)) {
                            ends = true;
                            break;
                        }""",
)
patch(
    "src/ir/pipeline.cpp",
    """        if (!t || t->op != Op::CondBr || never[b->id] || b->succs[0] == b->succs[1]) continue;""",
    """        if (!t || t->op != Op::CondBr || never[b->id] || b->succs[0] == b->succs[1]) continue;
        if (t->ops[0]->op == Op::Syscall && asm_kind(t->ops[0]) == AsmOp::EhEdgeCheck) continue;""",
)

# 21d. Backend options: decouple unwind_tables from debug, add EhSite to FuncDebug, add allow_call_saves to RegAllocConfig.
patch(
    "src/backend/backend.h",
    """    bool debug = false;
    bool frame_pointer = false;""",
    """    bool debug = false;
    bool unwind_tables = false;
    bool frame_pointer = false;""",
)
patch(
    "src/backend/backend.h",
    """    Vec<Pair<u8, i16>> saves;
    Vec<i32> var_off;
};""",
    """    Vec<Pair<u8, i32>> saves;
    struct EhSite {
        u32 call_start;
        u32 call_end;
        u32 lp_offset;
        u8 kind;
    };
    Vec<EhSite> eh_sites;
    Vec<i32> var_off;
};""",
)
patch(
    "src/backend/backend.h",
    """    bool debug = false;
    bool symbols = false;""",
    """    bool debug = false;
    bool unwind_tables = false;
    bool symbols = false;""",
)
patch(
    "src/backend/regalloc.h",
    """    bool own_slots = false;""",
    """    bool own_slots = false;
    bool allow_call_saves = true;""",
)
patch(
    "src/backend/regalloc.cpp",
    """        if (mark_savable(order)) {""",
    """        if (cfg_.allow_call_saves && mark_savable(order)) {""",
)
patch(
    "src/backend/funcalloc.h",
    """        cfg.own_slots = f_.calls_setjmp;""",
    """        cfg.own_slots = f_.calls_setjmp || has_eh_edges(f_);
        cfg.allow_call_saves = !has_eh_edges(f_);""",
)

# 21e. x64/codegen.cpp: split dbg_ / cfi_, force FP when has_eh_, handle EhEdgeCheck/EhExcPtr,
#      record & remap EhSites, fix stack_bytes CFI under omit_fp_, sort/dedup remapped lines & CFI.
patch(
    "src/arch/x64/codegen.cpp",
    """        if (link.debug) [[unlikely]] {
            FuncDebug d = fc.dbg ? std::move(*fc.dbg) : FuncDebug();
            d.func = f;
            d.start = u32(base), d.entry = u32(base + fc.entry);
            d.end = u32(base + fc.a.code.size());
            for (auto& l : d.lines) l.first += u32(base);
            for (CfiRow& r : d.cfi) r.at += u32(base);
            link.funcs.push_back(std::move(d));
        }""",
    """        if (link.debug || link.unwind_tables) [[unlikely]] {
            FuncDebug d = fc.dbg ? std::move(*fc.dbg) : FuncDebug();
            d.func = f;
            d.start = u32(base), d.entry = u32(base + fc.entry);
            d.end = u32(base + fc.a.code.size());
            for (auto& l : d.lines) l.first += u32(base);
            for (CfiRow& r : d.cfi) r.at += u32(base);
            for (auto& e : d.eh_sites) {
                e.call_start += u32(base);
                e.call_end += u32(base);
                e.lp_offset += u32(base);
            }
            link.funcs.push_back(std::move(d));
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """          bmi_(own(f, o.isa & Bmi, Bmi)), bmi2_(own(f, o.isa & Bmi2, Bmi2)), lzcnt_(own(f, o.isa & Lzcnt, Lzcnt)), keep_fp_(o.frame_pointer),
          dbg_(o.debug), pie_(o.pie), ssp_level_(o.stack_protector), ssp_fail_(o.stack_chk_fail) {""",
    """          bmi_(own(f, o.isa & Bmi, Bmi)), bmi2_(own(f, o.isa & Bmi2, Bmi2)), lzcnt_(own(f, o.isa & Lzcnt, Lzcnt)),
          keep_fp_(o.frame_pointer || has_eh_edges(f)),
          dbg_(o.debug), cfi_(o.debug || o.unwind_tables || has_eh_edges(f)), has_eh_(has_eh_edges(f)),
          pie_(o.pie), ssp_level_(o.stack_protector), ssp_fail_(o.stack_chk_fail) {
        if (has_eh_) {
            if (const Vec<EhEdge>* ee = eh_edges_of(f)) {
                for (usize k = 0; k < ee->size(); ++k)
                    eh_edge_idx_.emplace((*ee)[k].call, k);
            }
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    void run() {
        if (dbg_) [[unlikely]] out_.dbg = std::make_unique<FuncDebug>();""",
    """    void run() {
        if (cfi_ || dbg_) [[unlikely]] out_.dbg = std::make_unique<FuncDebug>();""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        if (dbg_) [[unlikely]] cfi_saves();""",
    """        if (cfi_) [[unlikely]] cfi_saves();""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    bool dbg_;
    bool pie_;""",
    """    bool dbg_;
    bool cfi_;
    bool has_eh_;
    struct PendingEhSite {
        u32 call_start;
        u32 call_end;
        Block* lp;
        u8 kind;
    };
    UnorderedMap<const Inst*, usize> eh_edge_idx_;
    Vec<PendingEhSite> pending_eh_sites_;
    bool pie_;""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """            if (dbg_) [[unlikely]]
                cfi_frame(wrap_ ? !wrap_roots_[b->id] && (framed_blocks_[b->id] || restore_at_[b->id]) : true);""",
    """            if (cfi_) [[unlikely]]
                cfi_frame(wrap_ ? !wrap_roots_[b->id] && (framed_blocks_[b->id] || restore_at_[b->id]) : true);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """            const bool plain = !opt_ && !dbg_ && seg_at_.empty() && !any_def_slot_;""",
    """            const bool plain = !opt_ && !dbg_ && !cfi_ && seg_at_.empty() && !any_def_slot_;""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        for (const TableFix& tf : table_fix_) {
            i64 to = i64(block_pos_[jump_target_[tf.target->id]->id]);
            if (pie_) a_.patch64(tf.at, u64(to - i64(tf.base)));
            else out_.abs.push_back({u32(tf.at), -1, to, false, false, false, false, true});
        }
    }""",
    """        for (const TableFix& tf : table_fix_) {
            i64 to = i64(block_pos_[jump_target_[tf.target->id]->id]);
            if (pie_) a_.patch64(tf.at, u64(to - i64(tf.base)));
            else out_.abs.push_back({u32(tf.at), -1, to, false, false, false, false, true});
        }
        if (has_eh_ && out_.dbg && !pending_eh_sites_.empty()) {
            out_.dbg->eh_sites.reserve(pending_eh_sites_.size());
            for (const PendingEhSite& pe : pending_eh_sites_) {
                u32 lp_off = u32(block_pos_[jump_target_[pe.lp->id]->id]);
                out_.dbg->eh_sites.push_back({pe.call_start, pe.call_end, lp_off, pe.kind});
            }
            std::sort(out_.dbg->eh_sites.begin(), out_.dbg->eh_sites.end(),
                      [](const FuncDebug::EhSite& a, const FuncDebug::EhSite& b) { return a.call_start < b.call_start; });
        }
    }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        if (dbg_) [[unlikely]] {
            cursor = 0;
            for (auto& l : out_.dbg->lines) l.first = u32(map(l.first));
            cursor = 0;
            for (CfiRow& r : out_.dbg->cfi) r.at = u32(map(r.at));
            cursor = 0;
        }""",
    """        if ((dbg_ || cfi_) && out_.dbg) [[unlikely]] {
            if (dbg_ && !out_.dbg->lines.empty()) {
                cursor = 0;
                for (auto& l : out_.dbg->lines) l.first = u32(map(l.first));
                std::stable_sort(out_.dbg->lines.begin(), out_.dbg->lines.end(),
                                 [](const auto& a, const auto& b) { return a.first < b.first; });
                usize w = 0;
                for (usize k = 0; k < out_.dbg->lines.size(); ++k) {
                    if (w > 0 && out_.dbg->lines[w - 1].first == out_.dbg->lines[k].first)
                        out_.dbg->lines[w - 1] = out_.dbg->lines[k];
                    else
                        out_.dbg->lines[w++] = out_.dbg->lines[k];
                }
                out_.dbg->lines.resize(w);
            }
            if (cfi_ && !out_.dbg->cfi.empty()) {
                cursor = 0;
                for (CfiRow& r : out_.dbg->cfi) r.at = u32(map(r.at));
                std::stable_sort(out_.dbg->cfi.begin(), out_.dbg->cfi.end(),
                                 [](const CfiRow& a, const CfiRow& b) { return a.at < b.at; });
                usize w = 0;
                for (usize k = 0; k < out_.dbg->cfi.size(); ++k) {
                    if (w > 0 && out_.dbg->cfi[w - 1].at == out_.dbg->cfi[k].at)
                        out_.dbg->cfi[w - 1] = out_.dbg->cfi[k];
                    else
                        out_.dbg->cfi[w++] = out_.dbg->cfi[k];
                }
                out_.dbg->cfi.resize(w);
            }
            if (has_eh_ && !pending_eh_sites_.empty()) {
                out_.dbg->eh_sites.reserve(pending_eh_sites_.size());
                for (const PendingEhSite& pe : pending_eh_sites_) {
                    cursor = 0;
                    u32 m_cs = u32(map(pe.call_start));
                    cursor = 0;
                    u32 m_ce = u32(map(pe.call_end));
                    u32 m_lp = u32(new_label[label_of[jump_target_[pe.lp->id]->id]]);
                    out_.dbg->eh_sites.push_back({m_cs, m_ce, m_lp, pe.kind});
                }
                std::sort(out_.dbg->eh_sites.begin(), out_.dbg->eh_sites.end(),
                          [](const FuncDebug::EhSite& a, const FuncDebug::EhSite& b) { return a.call_start < b.call_start; });
            }
            cursor = 0;
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    void cond_branch(Inst* br, Block* next) {
        branch_from_ = br->block;
        Block* t = br->block->succs[0];
        Block* f = br->block->succs[1];
        Inst* c = br->ops[0];""",
    """    void cond_branch(Inst* br, Block* next) {
        branch_from_ = br->block;
        Block* t = br->block->succs[0];
        Block* f = br->block->succs[1];
        Inst* c = br->ops[0];
        if (c->op == Op::Syscall && asm_kind(c) == AsmOp::EhEdgeCheck) {
            jump_to(f, next);
            return;
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """            a_.push(RBP);
            if (dbg_) [[unlikely]] cfi(dw_rsp, 16, 1);
            a_.mov_rr(RBP, RSP, true);
            if (dbg_) [[unlikely]] cfi(dw_rbp, 16, 1);
        }
        for (usize k = 0; k < saved_regs_.size(); ++k) {
            a_.push(saved_regs_[k]);
            if (dbg_) [[unlikely]] cfi_saved(k + 1, 0);
        }
        grow_frame(i32(frame_size_));
        if (ssp_) {
            a_.rm({0x8B}, R11, tcb_canary, true, false, tcb_prefix);
            a_.mov_mr(frame_mem(canary_off_), R11, 8);
        }
        if (dbg_) [[unlikely]] cfi_frame(true);""",
    """            a_.push(RBP);
            if (cfi_) [[unlikely]] cfi(dw_rsp, 16, 1);
            a_.mov_rr(RBP, RSP, true);
            if (cfi_) [[unlikely]] cfi(dw_rbp, 16, 1);
        }
        for (usize k = 0; k < saved_regs_.size(); ++k) {
            a_.push(saved_regs_[k]);
            if (cfi_) [[unlikely]] cfi_saved(k + 1, 0);
        }
        grow_frame(i32(frame_size_));
        if (ssp_) {
            a_.rm({0x8B}, R11, tcb_canary, true, false, tcb_prefix);
            a_.mov_mr(frame_mem(canary_off_), R11, 8);
        }
        if (cfi_) [[unlikely]] cfi_frame(true);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        a_.ret();
        if (dbg_) [[unlikely]] cfi_frame(framed_);""",
    """        a_.ret();
        if (cfi_) [[unlikely]] cfi_frame(framed_);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        a_.pop(RBP);
        if (dbg_) [[unlikely]] cfi(dw_rsp, 8, 0);""",
    """        a_.pop(RBP);
        if (cfi_) [[unlikely]] cfi(dw_rsp, 8, 0);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        if (frame_size_) a_.alu_ri(Alu::Add, RSP, i32(frame_size_), true);
        if (dbg_) [[unlikely]] cfi_saved(saved_regs_.size(), 0);
        pop_saved();
    }
    void pop_saved() {
        for (usize k = saved_regs_.size(); k-- > 0;) {
            a_.pop(saved_regs_[k]);
            if (dbg_) [[unlikely]] cfi_saved(k, 0);
        }""",
    """        if (frame_size_) a_.alu_ri(Alu::Add, RSP, i32(frame_size_), true);
        if (cfi_) [[unlikely]] cfi_saved(saved_regs_.size(), 0);
        pop_saved();
    }
    void pop_saved() {
        for (usize k = saved_regs_.size(); k-- > 0;) {
            a_.pop(saved_regs_[k]);
            if (cfi_) [[unlikely]] cfi_saved(k, 0);
        }""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        if (f_.decl_line) out_.dbg->lines.push_back({0, f_.decl_line}), last_line_ = f_.decl_line;""",
    """        if (dbg_ && f_.decl_line) out_.dbg->lines.push_back({0, f_.decl_line}), last_line_ = f_.decl_line;""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """            case AsmOp::Trap: a_.ud2(); return;""",
    """            case AsmOp::Trap: a_.ud2(); return;
            case AsmOp::EhEdgeCheck:
            case AsmOp::EhExcPtr: return;""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """        return k == AsmOp::AtomicLoad || k == AsmOp::AtomicStore || k == AsmOp::AtomicXadd || k == AsmOp::AtomicXchg
            || (i->ops.empty() && ((k >= AsmOp::Pause && k <= AsmOp::Sfence) || k == AsmOp::Barrier));""",
    """        return k == AsmOp::AtomicLoad || k == AsmOp::AtomicStore || k == AsmOp::AtomicXadd || k == AsmOp::AtomicXchg
            || k == AsmOp::EhEdgeCheck || k == AsmOp::EhExcPtr
            || (i->ops.empty() && ((k >= AsmOp::Pause && k <= AsmOp::Sfence) || k == AsmOp::Barrier));""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    void plain_atomic_access(Inst* i) {
        bool lock_or = asm_kind(i) == AsmOp::Mfence && asm_arg(i);""",
    """    void plain_atomic_access(Inst* i) {
        if (asm_kind(i) == AsmOp::EhEdgeCheck) return;
        if (asm_kind(i) == AsmOp::EhExcPtr) {
            if (loc_[i->id] != no_loc) {
                Reg d = dest(i, STmp);
                if (d != RAX) a_.mov_rr(d, RAX, true);
                finish(i, d);
            }
            return;
        }
        bool lock_or = asm_kind(i) == AsmOp::Mfence && asm_arg(i);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """                    a_.byte(0x41), a_.byte(0xFF), a_.byte(0xD2); // call r10
                    if (stack_bytes) a_.alu_ri(Alu::Add, RSP, stack_bytes, true);""",
    """                    if (cfi_ && omit_fp_ && stack_bytes) [[unlikely]]
                        cfi_saved(saved_regs_.size(), i32(frame_size_) + stack_bytes);
                    u32 eh_cs = u32(a_.here());
                    a_.byte(0x41), a_.byte(0xFF), a_.byte(0xD2); // call r10
                    u32 eh_ce = u32(a_.here());
                    if (has_eh_) {
                        if (auto eit = eh_edge_idx_.find(i); eit != eh_edge_idx_.end()) {
                            if (const Vec<EhEdge>* ee = eh_edges_of(f_)) {
                                const auto& ed = (*ee)[eit->second];
                                Block* live_lp = nullptr;
                                if (i->block && i->block->succs.size() == 2) {
                                    Inst* term = i->block->terminator();
                                    if (term && term->op == Op::CondBr && term->ops[0]->op == Op::Syscall
                                        && asm_kind(term->ops[0]) == AsmOp::EhEdgeCheck) {
                                        live_lp = i->block->succs[0];
                                    }
                                }
                                if (!live_lp && ed.landing && usize(ed.landing->id) < f_.blocks.size()
                                    && f_.blocks[usize(ed.landing->id)] == ed.landing) {
                                    live_lp = ed.landing;
                                }
                                if (live_lp) pending_eh_sites_.push_back({eh_cs, eh_ce, live_lp, ed.kind});
                            }
                        }
                    }
                    if (stack_bytes) a_.alu_ri(Alu::Add, RSP, stack_bytes, true);
                    if (cfi_ && omit_fp_ && stack_bytes) [[unlikely]] cfi_frame(framed_);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """                        dispatch(4, id, i->callee);
                        if (dbg_) [[unlikely]] cfi_frame(framed_);
                        return;
                    }
                    out_.calls.push_back({a_.jmp(), i->callee});
                    if (dbg_) [[unlikely]] cfi_frame(framed_);""",
    """                        dispatch(4, id, i->callee);
                        if (cfi_) [[unlikely]] cfi_frame(framed_);
                        return;
                    }
                    out_.calls.push_back({a_.jmp(), i->callee});
                    if (cfi_) [[unlikely]] cfi_frame(framed_);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """                } else {
                    if (mod_.object_mode && i->callee && i->callee->undefined && i->callee->is_variadic) a_.mov_r_i32(RAX, u32(fi));
                    out_.calls.push_back({a_.call(), i->callee});
                }
                if (stack_bytes) a_.alu_ri(Alu::Add, RSP, stack_bytes, true);""",
    """                } else {
                    if (cfi_ && omit_fp_ && stack_bytes) [[unlikely]]
                        cfi_saved(saved_regs_.size(), i32(frame_size_) + stack_bytes);
                    if (mod_.object_mode && i->callee && i->callee->undefined && i->callee->is_variadic) a_.mov_r_i32(RAX, u32(fi));
                    u32 eh_cs = u32(a_.here());
                    out_.calls.push_back({a_.call(), i->callee});
                    u32 eh_ce = u32(a_.here());
                    if (has_eh_) {
                        if (auto eit = eh_edge_idx_.find(i); eit != eh_edge_idx_.end()) {
                            if (const Vec<EhEdge>* ee = eh_edges_of(f_)) {
                                const auto& ed = (*ee)[eit->second];
                                Block* live_lp = nullptr;
                                if (i->block && i->block->succs.size() == 2) {
                                    Inst* term = i->block->terminator();
                                    if (term && term->op == Op::CondBr && term->ops[0]->op == Op::Syscall
                                        && asm_kind(term->ops[0]) == AsmOp::EhEdgeCheck) {
                                        live_lp = i->block->succs[0];
                                    }
                                }
                                if (!live_lp && ed.landing && usize(ed.landing->id) < f_.blocks.size()
                                    && f_.blocks[usize(ed.landing->id)] == ed.landing) {
                                    live_lp = ed.landing;
                                }
                                if (live_lp) pending_eh_sites_.push_back({eh_cs, eh_ce, live_lp, ed.kind});
                            }
                        }
                    }
                }
                if (stack_bytes) a_.alu_ri(Alu::Add, RSP, stack_bytes, true);
                if (cfi_ && omit_fp_ && stack_bytes) [[unlikely]] cfi_frame(framed_);""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    if (!opts_.debug && !opts_.symbols)
        out.code_hash = std::hash<StringView>{}({reinterpret_cast<const char*>(out.a.code.data()), out.a.code.size()});""",
    """    if (!opts_.debug && !opts_.unwind_tables && !opts_.symbols)
        out.code_hash = std::hash<StringView>{}({reinterpret_cast<const char*>(out.a.code.data()), out.a.code.size()});""",
)
patch(
    "src/arch/x64/codegen.cpp",
    """    img.link.debug = opts_.debug, img.link.input = opts_.input, img.link.cxx = opts_.cxx;
    img.link.symbols = opts_.symbols;
    for (Function* f : m.funcs) {""",
    """    img.link.debug = opts_.debug, img.link.unwind_tables = opts_.unwind_tables, img.link.input = opts_.input, img.link.cxx = opts_.cxx;
    img.link.symbols = opts_.symbols;
    for (Function* f : m.funcs) {""",
)

# 22. v0.5.0: AArch64 object_mode support (Mach-O ARM64 + ELF64 AArch64)
patch(
    "src/arch/a64/a64_asm.h",
    "inline u32 br(u32 rn) { return 0xD61F0000u | rn << 5; }\n",
    "inline u32 br(u32 rn) { return 0xD61F0000u | rn << 5; }\ninline u32 blr(u32 rn) { return 0xD63F0000u | rn << 5; }\n",
)

patch(
    "src/arch/a64/codegen.cpp",
    """struct FuncCode {
    A64Asm a;
    Vec<DataFix> data;
    Vec<CallFix> calls;
    Vec<Pair<u32, u32>> code_words;
};""",
    """struct FuncCode {
    A64Asm a;
    Vec<DataFix> data;
    Vec<CallFix> calls;
    Vec<Pair<u32, u32>> code_words;
    Unique<FuncDebug> dbg;
};""",
)

patch(
    "src/arch/a64/codegen.cpp",
    "i32 next_arg(bool fp, u32 (&n)[3]) { return n[fp] < 8 ? i32(n[fp]++) : -1 - i32(n[2]++); }\n",
    """i32 next_arg(bool fp, u32 (&n)[3]) { return n[fp] < 8 ? i32(n[fp]++) : -1 - i32(n[2]++); }
struct A64ArgLoc {
    i32 reg = -1;      // 0..7 GPR, 8 = sret x8, V+0..V+7 FPR, -1 = stack
    i32 stack_off = 0; // byte offset from outgoing SP / incoming arg base
    u32 size = 8;      // natural byte size for packed Darwin stack args
};
struct A64ArgCursor {
    u32 g = 0, f = 0, off = 0;
};
inline u8 a64_param_flags(const Function* fn, usize idx) {
    u8 fl = fn && idx < fn->restrict_params.size() ? fn->restrict_params[idx] : 0;
    if constexpr (target_os_macos) {
        if (fn && fn->is_variadic && !fn->is_indirect_sentinel && idx >= fn->params.size())
            fl |= 4; // Darwin AAPCS64: ALL variadic trailing args go on the stack in 8-byte slots
    }
    return fl;
}
inline A64ArgLoc next_a64_arg(Ty t, u8 flags, bool pack_narrow, A64ArgCursor& c) {
    bool fp = in_v(t);
    u32 sz = max<u32>(1, min<u32>(16, ty_size(t)));
    if ((flags & 8) != 0) {
        return {i32(X8), 0, 8};
    }
    if ((flags & 4) != 0) {
        // Explicit stack arg (ByVal, spilled HFA/HVA, or Darwin variadic)
        if (sz >= 16) {
            c.off = (c.off + 15u) & ~15u;
            i32 o = i32(c.off);
            c.off += 16;
            return {-1, o, 16};
        } else if (t == Ty::F32) {
            c.off = (c.off + 3u) & ~3u;
            i32 o = i32(c.off);
            c.off += 4;
            return {-1, o, 4};
        }
        c.off = (c.off + 7u) & ~7u;
        i32 o = i32(c.off);
        c.off += 8;
        return {-1, o, 8};
    }
    if (!fp && (flags & 16) != 0) {
        // AAPCS64 i128: Linux requires even-GPR pair; both Linux and Darwin forbid splitting x7 + stack.
        if constexpr (!target_os_macos) {
            if (c.g & 1u) ++c.g;
        }
        if (c.g >= 7u) c.g = 8u;
    }
    if (fp) {
        if (c.f < 8u) return {V + i32(c.f++), 0, sz};
    } else {
        if (c.g < 8u) return {i32(c.g++), 0, sz};
    }
    if (sz >= 16) {
        c.off = (c.off + 15u) & ~15u;
        i32 o = i32(c.off);
        c.off += 16;
        return {-1, o, 16};
    }
    if (!fp && (flags & 16) != 0) {
        c.off = (c.off + 15u) & ~15u;
        i32 o = i32(c.off);
        c.off += 8;
        return {-1, o, 8};
    }
    if (pack_narrow) {
        u32 al = sz;
        c.off = (c.off + al - 1u) & ~(al - 1u);
        i32 o = i32(c.off);
        c.off += sz;
        return {-1, o, sz};
    }
    c.off = (c.off + 7u) & ~7u;
    i32 o = i32(c.off);
    c.off += 8;
    return {-1, o, 8};
}
inline u32 a64_size_log2(u32 bytes) {
    return bytes <= 1 ? 0 : bytes <= 2 ? 1 : bytes <= 4 ? 2 : bytes <= 8 ? 3 : 4;
}
inline bool is_a64_sret_call(const Inst* c) {
    if (!c || !c->callee) return false;
    if (c->callee->is_indirect_sentinel) return (a64_param_flags(c->callee, 1) & 8) != 0;
    return (a64_param_flags(c->callee, 0) & 8) != 0;
}
""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    FuncGen(Function& f, const Module& m, FuncCode& out, bool optimized, bool keep_fp, bool long_branches, bool short_tests)
        : FuncAlloc(f, false), mod_(m), out_(out), a_(out.a), optimized_(optimized), long_(long_branches), tests_(short_tests),
          bare_(optimized && !keep_fp) {}""",
    """    FuncGen(Function& f, const Module& m, FuncCode& out, bool optimized, bool keep_fp, bool long_branches, bool short_tests,
            bool emit_debug = false, bool emit_unwind = false)
        : FuncAlloc(f, false), mod_(m), out_(out), a_(out.a), optimized_(optimized), long_(long_branches), tests_(short_tests),
          has_eh_(has_eh_edges(f)), dbg_(emit_debug), cfi_(emit_debug || emit_unwind || has_eh_),
          use_lse_(target_os_macos || (mod_.object_mode ? mod_.a64_lse : a64_lse)),
          bare_(optimized && !keep_fp && !has_eh_edges(f) && !emit_debug && !emit_unwind) {
        if (has_eh_) {
            if (const Vec<EhEdge>* ee = eh_edges_of(f_)) {
                for (usize k = 0; k < ee->size(); ++k) eh_edge_idx_.emplace((*ee)[k].call, k);
            }
        }
        if (dbg_ || cfi_) {
            out_.dbg = std::make_unique<FuncDebug>();
            out_.dbg->func = &f_;
            out_.dbg->has_cfi = cfi_;
        }
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    bool frame_ = false, record_ = true;
    bool may_tail_ = false;
    bool facts_ = false, has_call_ = false, needs_fp_ = false, stack_params_ = false, lr_temp_ = false;
    Inst* tail_ret_ = nullptr;""",
    """    bool frame_ = false, record_ = true;
    bool may_tail_ = false;
    bool has_eh_ = false, dbg_ = false, cfi_ = false, use_lse_ = true, lp_exc_in_s2_ = false;
    bool facts_ = false, has_call_ = false, needs_fp_ = false, stack_params_ = false, lr_temp_ = false;
    Inst* tail_ret_ = nullptr;
    UnorderedMap<const Inst*, usize> eh_edge_idx_;
    struct PendingEhSite {
        u32 call_start;
        u32 call_end;
        Block* lp;
        u8 kind;
    };
    Vec<PendingEhSite> pending_eh_sites_;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    static bool calls(const Inst* i) {
        return i->op == Op::Call || (i->op == Op::Syscall && !in_place_asm(i));
    }
    static bool in_place_asm(const Inst* i) {
        if (i->op != Op::Syscall) return false;
        switch (asm_kind(i)) {
            case AsmOp::Pause:""",
    """    bool is_obj_tls_call(const Inst* i) const {
        return mod_.object_mode && i->op == Op::GlobalAddr && i->imm >= 0 && mod_.globals[usize(i->imm)].tls;
    }
    bool is_got_addr(const Inst* g) const {
        if (!mod_.object_mode || g->op != Op::GlobalAddr || g->imm < 0) return false;
        const Global& gl = mod_.globals[usize(g->imm)];
        return !gl.tls && (gl.is_extern || gl.func_target != nullptr);
    }
    bool calls(const Inst* i) const {
        return i->op == Op::Call || (i->op == Op::Syscall && !in_place_asm(i)) || is_obj_tls_call(i);
    }
    static bool in_place_asm(const Inst* i) {
        if (i->op != Op::Syscall) return false;
        switch (asm_kind(i)) {
            case AsmOp::EhEdgeCheck:
            case AsmOp::EhExcPtr:
            case AsmOp::Pause:""",
)

patch(
    "src/arch/a64/codegen.cpp",
    "    static bool fixed_reg_op(Op op) { return op == Op::Call || op == Op::Syscall; }\n",
    "    bool fixed_reg_op(Op op) const { return op == Op::Call || op == Op::Syscall || (mod_.object_mode && op == Op::GlobalAddr); }\n",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        if (i->op == Op::Ret)
            for (usize k = 0; k < i->ops.size() && k < 2; ++k) hint(i->ops[k], result_reg(i->ops[0], k ? i->ops[1] : nullptr));
        if (i->op == Op::Call) {
            u32 n[3] = {};
            for (Inst* o : i->ops)
                if (i32 r = next_arg(in_v(o->ty), n); r >= 0) hint(o, in_v(o->ty) ? V + r : r);
        }""",
    """        if (i->op == Op::Ret) {
            if (i->ops.size() > 2) {
                for (usize k = 0; k < i->ops.size() && k < 4; ++k)
                    hint(i->ops[k], (in_v(i->ops[k]->ty) ? V : 0) + i32(k));
            } else {
                for (usize k = 0; k < i->ops.size() && k < 2; ++k)
                    hint(i->ops[k], result_reg(i->ops[0], k ? i->ops[1] : nullptr));
            }
        }
        if (i->op == Op::Call) {
            bool indirect = i->callee && i->callee->is_indirect_sentinel;
            usize start = indirect ? 1 : 0;
            A64ArgCursor ac;
            for (usize k = start; k < i->ops.size(); ++k) {
                Inst* o = i->ops[k];
                A64ArgLoc al = next_a64_arg(o->ty, a64_param_flags(i->callee, k), target_os_macos && mod_.object_mode, ac);
                if (al.reg >= 0) hint(o, al.reg);
            }
        }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    void arg_hints() {
        Vec<i32> reg(f_.params.size(), -1);
        u32 n[3] = {};
        for (usize k = 0; k < f_.params.size(); ++k)
            if (i32 r = next_arg(in_v(f_.params[k]), n); r >= 0) reg[k] = in_v(f_.params[k]) ? V + r : r;
        for (Inst* i : f_.blocks[0]->insts)
            if (i->op == Op::Arg && usize(i->imm) < reg.size() && reg[i->imm] >= 0)
                intervals_[i->id].fixed_hint = i8(reg[i->imm]);
    }""",
    """    void arg_hints() {
        Vec<i32> reg(f_.params.size(), -1);
        A64ArgCursor ac;
        for (usize k = 0; k < f_.params.size(); ++k) {
            A64ArgLoc al = next_a64_arg(f_.params[k], a64_param_flags(&f_, k), target_os_macos && mod_.object_mode, ac);
            if (al.reg >= 0) reg[k] = al.reg;
        }
        for (Inst* i : f_.blocks[0]->insts)
            if (i->op == Op::Arg && usize(i->imm) < reg.size() && reg[i->imm] >= 0)
                intervals_[i->id].fixed_hint = i8(reg[i->imm]);
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    static bool rematerializable(const Inst* i) {
        return i->op == Op::Const || i->op == Op::FConst || i->op == Op::GlobalAddr || i->op == Op::StrAddr;
    }""",
    """    bool rematerializable(const Inst* i) const {
        if (i->op == Op::GlobalAddr && is_obj_tls_call(i)) return false;
        return i->op == Op::Const || i->op == Op::FConst || i->op == Op::GlobalAddr || i->op == Op::StrAddr;
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        if (target_os_macos && c->callee && c->callee->undefined && c->ty == Ty::I32) return false;
        u32 n[3] = {};
        for (const Inst* o : c->ops) next_arg(in_v(o->ty), n);
        return n[2] == 0;""",
    """        if (has_eh_ && eh_edge_idx_.find(c) != eh_edge_idx_.end()) return false;
        if (target_os_macos && c->callee && c->callee->undefined && c->ty == Ty::I32) return false;
        bool indirect = c->callee && c->callee->is_indirect_sentinel;
        usize start = indirect ? 1 : 0;
        A64ArgCursor ac;
        for (usize k = start; k < c->ops.size(); ++k)
            next_a64_arg(c->ops[k]->ty, a64_param_flags(c->callee, k), target_os_macos && mod_.object_mode, ac);
        return ac.off == 0;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """            auto tls = [&](const Inst* g) { return tls_global(g) && (target_os_macos || tls_bound >> 24); };
            if (is_asm(i, AsmOp::ReturnAddr) || is_asm(i, AsmOp::FrameAddr)) needs_fp_ = true;
            if (tls(i) || any_of(i->ops, tls)) lr_temp_ = true;
            if (i->op == Op::Alloca) align_ = max(align_, i->align()), alloca = true;
        }
        may_tail_ = !alloca && !f_.calls_setjmp;
        u32 n[3] = {};
        for (Ty t : f_.params) next_arg(in_v(t), n);
        stack_params_ = n[2] > 0;
        for (Inst* i : insts_of(f_))
            if (!i->dead && i->op == Op::Call && !tail_call(i)) has_call_ = true;
        if (needs_fp_ || align_ > 16) bare_ = false;""",
    """            auto tls = [&](const Inst* g) { return tls_global(g) && (mod_.object_mode || target_os_macos || tls_bound >> 24); };
            if (is_asm(i, AsmOp::ReturnAddr) || is_asm(i, AsmOp::FrameAddr)) needs_fp_ = true;
            if (tls(i) || any_of(i->ops, tls)) {
                lr_temp_ = true;
                if (mod_.object_mode) has_call_ = true;
            }
            if (i->op == Op::Alloca) align_ = max(align_, i->align()), alloca = true;
        }
        may_tail_ = !alloca && !f_.calls_setjmp && !has_eh_;
        A64ArgCursor ac;
        for (usize k = 0; k < f_.params.size(); ++k)
            next_a64_arg(f_.params[k], a64_param_flags(&f_, k), target_os_macos && mod_.object_mode, ac);
        stack_params_ = ac.off > 0;
        for (Inst* i : insts_of(f_))
            if (!i->dead && i->op == Op::Call && !tail_call(i)) has_call_ = true;
        if (needs_fp_ || align_ > 16 || has_eh_ || dbg_ || cfi_) bare_ = false;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        for (Block* b : body)
            if (any_of(b->insts, [](const Inst* i) { return calls(i) || i->op == Op::Syscall; })) return false;""",
    """        for (Block* b : body)
            if (any_of(b->insts, [&](const Inst* i) { return calls(i) || i->op == Op::Syscall; })) return false;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    "        record_ = !bare_ && (has_call_ || needs_record());\n",
    """        bool has_callee_saved = (used_mask_ & ((((RegMask{1} << 10) - 1) << 19) | (((RegMask{1} << 8) - 1) << (V + 8)))) != 0;
        bool has_any_alloca = false;
        for (const Inst* x : insts_of(f_)) if (!x->dead && x->op == Op::Alloca) { has_any_alloca = true; break; }
        record_ = !bare_ && (has_call_ || needs_record() || (cfi_ && (out_area > 0 || n_spills_ > 0 || has_any_alloca || has_callee_saved)));
""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        auto made_in_place = [&](const Inst* i) {
            return (i->op == Op::Alloca && !indexed(i)) || !i->block
                || (!optimized_ && (i->op == Op::Const || i->op == Op::FConst || i->op == Op::GlobalAddr || i->op == Op::StrAddr));
        };""",
    """        auto made_in_place = [&](const Inst* i) {
            if (is_obj_tls_call(i)) return false;
            return (i->op == Op::Alloca && !indexed(i)) || !i->block
                || (!optimized_ && (i->op == Op::Const || i->op == Op::FConst || i->op == Op::GlobalAddr || i->op == Op::StrAddr));
        };""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """                if (g->dead || g->op != Op::GlobalAddr || g->imm < 0 || tls_global(g)
                    || skip_[g->id] != Fold::None || uses_[g->id].size() != 1)
                    continue;""",
    """                if (g->dead || g->op != Op::GlobalAddr || g->imm < 0 || tls_global(g) || is_got_addr(g)
                    || skip_[g->id] != Fold::None || uses_[g->id].size() != 1)
                    continue;""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """                if (u->block == b && (mem_user(u, g) || (skip_[u->id] == Fold::Address && u->ops[0] == g && u->ops[1]->op == Op::Const)))
                    skip_[g->id] = Fold::Page;""",
    """                if (u->block == b && (mem_user(u, g) || (skip_[u->id] == Fold::Address && u->ops[0] == g && u->ops[1]->op == Op::Const))) {
                    i64 k = (skip_[u->id] == Fold::Address && u->ops[1]->op == Op::Const) ? u->ops[1]->imm : 0;
                    if (!(target_os_macos && mod_.object_mode) || (k >= -0x7FF000 && k <= 0x7FF000))
                        skip_[g->id] = Fold::Page;
                }""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """    bool wrappable() const { return opt_ && !stack_params_ && !needs_fp_ && !lr_temp_ && !f_.calls_setjmp; }""",
    """    bool wrappable() const { return opt_ && !stack_params_ && !needs_fp_ && !lr_temp_ && !f_.calls_setjmp && !cfi_ && !has_eh_; }""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """        auto wanted = [](const Inst* c) {
            return c->op == Op::Const || c->op == Op::FConst || c->op == Op::GlobalAddr || c->op == Op::StrAddr;
        };""",
    """        auto wanted = [&](const Inst* c) {
            if (is_obj_tls_call(c)) return false;
            return c->op == Op::Const || c->op == Op::FConst || c->op == Op::GlobalAddr || c->op == Op::StrAddr;
        };""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """            case Op::ZExt: {
                u32 d = D(i, S0), r = R(x, S0);
                if (d != r) a_.ins(mov_reg(1, d, r));
                return done(i, d);
            }""",
    """            case Op::ZExt: {
                u32 d = D(i, S0), r = R(x, S0);
                if (x->ty == Ty::I32 || d != r) a_.ins(mov_reg(x->ty == Ty::I32 ? 0 : 1, d, r));
                return done(i, d);
            }""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """            e = R(i->ops[0], !a64_lse ? X18 : d);""",
    """            e = R(i->ops[0], !use_lse_ ? X18 : d);""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """        if (!a64_lse) slow.back = a_.pos(), slow_.push_back(slow);""",
    """        if (!use_lse_) slow.back = a_.pos(), slow_.push_back(slow);""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """            if (moves_at_entry(b)) edge_moves(b->preds[0], b, false);""",
    """            lp_exc_in_s2_ = false;
            if (has_eh_ && b->in_handler && (moves_at_entry(b) || (!entry_loads_.empty() && !entry_loads_[b->id].empty()))) {
                for (Inst* ci : b->insts) {
                    if (ci->dead || ci->op == Op::Phi) continue;
                    if (ci->op == Op::Syscall && asm_kind(ci) == AsmOp::EhExcPtr && live(ci)) {
                        a_.ins(mov_reg(1, S2, X0));
                        lp_exc_in_s2_ = true;
                    }
                    break;
                }
            }
            if (moves_at_entry(b)) edge_moves(b->preds[0], b, false);""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """                if (g->op == Op::GlobalAddr && !g->dead && g->imm >= 0 && !tls_global(g) && skip_[g->id] == Fold::None && !uses_[g->id].empty())""",
    """                if (g->op == Op::GlobalAddr && !g->dead && g->imm >= 0 && !tls_global(g) && !is_got_addr(g) && skip_[g->id] == Fold::None && !uses_[g->id].empty())""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """            if (i->op == Op::Call) {
                u32 n[3] = {};
                for (Inst* o : i->ops) next_arg(in_v(o->ty), n);
                out_area = max<u64>(out_area, 8 * n[2]);
            }""",
    """            if (i->op == Op::Call) {
                bool indirect = i->callee && i->callee->is_indirect_sentinel;
                usize start = indirect ? 1 : 0;
                A64ArgCursor ac;
                for (usize k = start; k < i->ops.size(); ++k)
                    next_a64_arg(i->ops[k]->ty, a64_param_flags(i->callee, k), target_os_macos && mod_.object_mode, ac);
                out_area = max<u64>(out_area, ac.off);
            }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        if (upper_ <= 504) {
            a_.ins(ldstp(false, false, 3, FP, LR, SP, -i32(upper_)));
        } else {
            sp_down(upper_ - 16);
            a_.ins(ldstp(false, false, 3, FP, LR, SP, -16));
        }
        a_.ins(mov_sp(FP, SP));
        save_regs(false, FP, 16);
        sp_down(lower_);""",
    """        if (cfi_ && out_.dbg) {
            // Initial CFA = SP + 0
            out_.dbg->cfi.push_back({u32(a_.pos()), 0, 31, 0});
        }
        if (upper_ <= 504) {
            a_.ins(ldstp(false, false, 3, FP, LR, SP, -i32(upper_)));
            if (cfi_ && out_.dbg) {
                out_.dbg->cfi.push_back({u32(a_.pos()), i32(upper_), 31, 0});
            }
        } else {
            sp_down(upper_ - 16);
            if (cfi_ && out_.dbg) {
                out_.dbg->cfi.push_back({u32(a_.pos()), i32(upper_ - 16), 31, 0});
            }
            a_.ins(ldstp(false, false, 3, FP, LR, SP, -16));
            if (cfi_ && out_.dbg) {
                out_.dbg->cfi.push_back({u32(a_.pos()), i32(upper_), 31, 0});
            }
        }
        a_.ins(mov_sp(FP, SP));
        save_regs(false, FP, 16);
        if (cfi_ && out_.dbg) {
            out_.dbg->saves.push_back({29, i32(-i32(upper_))});
            out_.dbg->saves.push_back({30, i32(-i32(upper_) + 8)});
            for (const SavedPair& p : saved_) {
                u8 base_reg = p.fp ? 64 : 0;
                out_.dbg->saves.push_back({u8(base_reg + p.a), i32(-i32(upper_) + 16 + p.at)});
                if (p.b != no_pair)
                    out_.dbg->saves.push_back({u8(base_reg + p.b), i32(-i32(upper_) + 16 + p.at + 8)});
            }
            out_.dbg->cfi.push_back({u32(a_.pos()), i32(upper_), 29, 1});
        }
        sp_down(lower_);""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    static i32 result_reg(const Inst* first, const Inst* second) {
        if (!second) return in_v(first->ty) ? V : 0;
        bool same = in_v(first->ty) == in_v(second->ty);
        return (in_v(second->ty) ? V : 0) + (same ? 1 : 0);
    }""",
    """    static i32 result_reg(const Inst* first, const Inst* second) {
        if (!second) return in_v(first->ty) ? V : 0;
        if (second->op == Op::CallHi && second->imm == -1)
            return in_v(second->ty) ? V : 0;
        if (second->op == Op::CallHi && second->imm > 0)
            return (in_v(second->ty) ? V : 0) + i32(second->imm);
        bool same = in_v(first->ty) == in_v(second->ty);
        return (in_v(second->ty) ? V : 0) + (same ? 1 : 0);
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """            case Op::GlobalAddr:
                if (tls_global(v)) {""",
    """            case Op::GlobalAddr:
                if (is_got_addr(v)) {
                    out_.data.push_back({u32(a_.pos()), i32(v->imm), 0, false, RelocKind::A64GotPage21});
                    a_.ins(0x90000000u | r);
                    out_.data.push_back({u32(a_.pos()), i32(v->imm), 0, false, RelocKind::A64GotLo12});
                    return a_.ins(ldst_uimm(3, 1, false, r, r, 0));
                }
                if (tls_global(v)) {""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        Inst* c = i->ops[0];
        u32 word, inverse;""",
    """        Inst* c = i->ops[0];
        if (c->op == Op::Syscall && asm_kind(c) == AsmOp::EhEdgeCheck) {
            leave_flags(blk);
            return jump(blk, f);
        }
        u32 word, inverse;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    bool paged(const Inst* g) const {
        return g->op == Op::GlobalAddr && g->imm >= 0 && !tls_global(g)
            && (skip_[g->id] == Fold::Remat || skip_[g->id] == Fold::Page);
    }""",
    """    bool paged(const Inst* g) const {
        return g->op == Op::GlobalAddr && g->imm >= 0 && !tls_global(g) && !is_got_addr(g)
            && (skip_[g->id] == Fold::Remat || skip_[g->id] == Fold::Page);
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    void call(Inst* i) {
        if (!i->callee) fatal("internal: a64: call without a callee in {}", codegen_fn);
        save_before_call(i);
        Vec<PMove> moves;
        u32 n[3] = {};
        for (Inst* o : i->ops) {
            bool fp = in_v(o->ty);
            i32 r = next_arg(fp, n);
            if (r >= 0) {
                moves.push_back({fp ? V + r : r, loc_of(o), o});
                continue;
            }
            i32 l = loc_of(o);
            if (l >= V) mem_access(3, 0, true, u32(l - V), SP, 8 * (-1 - r));
            else mem_access(3, 0, false, R(o, S0), SP, 8 * (-1 - r));
        }
        parallel(moves);
        Inst* r = next_inst(i);
        bool host_int = target_os_macos && i->callee->undefined && i->ty == Ty::I32;
        if (tail_call(i)) {
            epilogue(false);
            out_.calls.push_back({u32(a_.pos()), i->callee});
            a_.ins(b(0));
            tail_ret_ = r;
            return;
        }
        out_.calls.push_back({u32(a_.pos()), i->callee});
        a_.ins(bl(0));
        if (host_int) a_.ins(mov_reg(0, X0, X0));
        Inst* hi = next_inst(i);
        if (!hi || hi->op != Op::CallHi || hi->ops[0] != i || !live(hi)) hi = nullptr;
        Vec<PMove> results;
        if (i->ty != Ty::None && live(i)) results.push_back({loc_[i->id], result_reg(i, nullptr), i});
        if (hi) results.push_back({loc_[hi->id], result_reg(i, hi), hi});
        parallel(results);
        restore_after_call(i);
    }""",
    """    void call(Inst* i) {
        if (!i->callee) fatal("internal: a64: call without a callee in {}", codegen_fn);
        save_before_call(i);
        bool indirect = i->callee->is_indirect_sentinel;
        usize start = indirect ? 1 : 0;
        bool pack_narrow = target_os_macos && mod_.object_mode;
        Vec<PMove> moves;
        A64ArgCursor ac;
        for (usize k = start; k < i->ops.size(); ++k) {
            Inst* o = i->ops[k];
            A64ArgLoc al = next_a64_arg(o->ty, a64_param_flags(i->callee, k), pack_narrow, ac);
            if (al.reg >= 0) {
                moves.push_back({al.reg, loc_of(o), o});
                continue;
            }
            bool fp = in_v(o->ty);
            u32 ssz = a64_size_log2(al.size);
            if (fp) {
                u32 fsz = (al.size == 4) ? 2 : (al.size == 16 ? 4 : 3);
                mem_access(fsz, 0, true, F(o, FS0), SP, al.stack_off);
            } else {
                mem_access(ssz, 0, false, R(o, S0), SP, al.stack_off);
            }
        }
        if (indirect) {
            // Place fn ptr in T0 (x9): caller-saved, never an arg reg (x0..x8), never clobbered by move()/parallel()/epilogue().
            moves.push_back({i32(T0), loc_of(i->ops[0]), i->ops[0]});
        }
        parallel(moves);
        Inst* r = next_inst(i);
        bool host_int = mod_.object_mode ? (i->ty == Ty::I32 && (indirect || i->callee->undefined))
                                         : (target_os_macos && i->callee->undefined && i->ty == Ty::I32);
        if (tail_call(i)) {
            if (indirect) {
                epilogue(false);
                a_.ins(br(T0));
            } else {
                epilogue(false);
                out_.calls.push_back({u32(a_.pos()), i->callee});
                a_.ins(b(0));
            }
            tail_ret_ = r;
            return;
        }
        u32 eh_cs = u32(a_.pos());
        if (indirect) {
            a_.ins(blr(T0));
        } else {
            out_.calls.push_back({u32(a_.pos()), i->callee});
            a_.ins(bl(0));
        }
        u32 eh_ce = u32(a_.pos());
        if (has_eh_) {
            if (auto eit = eh_edge_idx_.find(i); eit != eh_edge_idx_.end()) {
                if (const Vec<EhEdge>* ee = eh_edges_of(f_)) {
                    const auto& ed = (*ee)[eit->second];
                    Block* live_lp = nullptr;
                    if (i->block && i->block->succs.size() == 2) {
                        Inst* term = i->block->terminator();
                        if (term && term->op == Op::CondBr && term->ops[0]->op == Op::Syscall
                            && asm_kind(term->ops[0]) == AsmOp::EhEdgeCheck) {
                            live_lp = i->block->succs[0];
                        }
                    }
                    if (!live_lp && ed.landing && usize(ed.landing->id) < f_.blocks.size()
                        && f_.blocks[usize(ed.landing->id)] == ed.landing) {
                        live_lp = ed.landing;
                    }
                    if (live_lp) pending_eh_sites_.push_back({eh_cs, eh_ce, live_lp, ed.kind});
                }
            }
        }
        if (host_int) a_.ins(mov_reg(0, X0, X0));
        Vec<PMove> results;
        if (i->ty != Ty::None && live(i)) results.push_back({loc_[i->id], result_reg(i, nullptr), i});
        // Collect all consecutive CallHi instructions consuming this call (supports 2/3/4-reg HFA returns!)
        const Vec<Inst*>& bi = i->block->insts;
        for (usize j = at_ + 1; j < bi.size(); ++j) {
            Inst* hi = bi[j];
            if (hi->dead) continue;
            if (hi->op != Op::CallHi || hi->ops.empty() || hi->ops[0] != i) break;
            if (live(hi)) results.push_back({loc_[hi->id], result_reg(i, hi), hi});
        }
        parallel(results);
        restore_after_call(i);
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    void in_place(Inst* i) {
        AsmOp k = asm_kind(i);
        switch (k) {
            case AsmOp::Pause:""",
    """    void in_place(Inst* i) {
        AsmOp k = asm_kind(i);
        switch (k) {
            case AsmOp::EhEdgeCheck: return;
            case AsmOp::EhExcPtr:
                if (live(i)) move(loc_[i->id], lp_exc_in_s2_ ? S2 : X0, i);
                lp_exc_in_s2_ = false;
                return;
            case AsmOp::Pause:""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        if (!a64_lse) {
            u32 t = e == X18 ? S0 : X18;
            if (t != X18 || !lse_held_) lse_test(t);
            lse_held_ = t == X18;
            if (long_) a_.ins(cbnz(0, t, 8));
            slow.at = a_.pos();
            a_.ins(long_ ? b(0) : cbz(0, t, 0));
        }""",
    """        if (!use_lse_) {
            if (mod_.object_mode) {
                slow.at = a_.pos();
                a_.ins(b(0));
            } else {
                u32 t = e == X18 ? S0 : X18;
                if (t != X18 || !lse_held_) lse_test(t);
                lse_held_ = t == X18;
                if (long_) a_.ins(cbnz(0, t, 8));
                slow.at = a_.pos();
                a_.ins(long_ ? b(0) : cbz(0, t, 0));
            }
        }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        switch (k) {
            case AsmOp::AtomicXchg: a_.ins(swpal(size, v, d, p) & ~weaker); break;""",
    """        if (!use_lse_ && mod_.object_mode) {
            slow.back = a_.pos();
            slow_.push_back(slow);
            atomic_result(i, d, false);
            return;
        }
        switch (k) {
            case AsmOp::AtomicXchg: a_.ins(swpal(size, v, d, p) & ~weaker); break;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    void slow_atomic(const SlowAtomic& s) {
        i64 away = i64(a_.pos()) - i64(s.at);
        a_.set(s.at, long_ ? b(away) : cbz(0, s.e == X18 ? S0 : X18, away));""",
    """    void slow_atomic(const SlowAtomic& s) {
        i64 away = i64(a_.pos()) - i64(s.at);
        a_.set(s.at, (long_ || mod_.object_mode) ? b(away) : cbz(0, s.e == X18 ? S0 : X18, away));""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """                if (!a64_lse) {
                    lse_test(S0);
                    a_.ins(cbz(0, S0, 12));
                    a_.ins(caspal(4, 6, 1));
                    a_.ins(b(11 * 4));""",
    """                if (!use_lse_) {
                    if (!mod_.object_mode) {
                        lse_test(S0);
                        a_.ins(cbz(0, S0, 12));
                        a_.ins(caspal(4, 6, 1));
                        a_.ins(b(11 * 4));
                    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """            case Op::Ret:
                if (i == tail_ret_) return;
                if (i->ops.size() == 2) {
                    Vec<PMove> moves = {{result_reg(i->ops[0], nullptr), loc_of(i->ops[0]), i->ops[0]},
                                        {result_reg(i->ops[0], i->ops[1]), loc_of(i->ops[1]), i->ops[1]}};
                    parallel(moves);
                } else if (!i->ops.empty()) {
                    move(result_reg(i->ops[0], nullptr), loc_of(i->ops[0]), i->ops[0]);
                }
                return epilogue();""",
    """            case Op::Ret:
                if (i == tail_ret_) return;
                if (i->ops.size() > 2) {
                    Vec<PMove> moves;
                    for (usize k = 0; k < i->ops.size() && k < 4; ++k)
                        moves.push_back({(in_v(i->ops[k]->ty) ? V : 0) + i32(k), loc_of(i->ops[k]), i->ops[k]});
                    parallel(moves);
                } else if (i->ops.size() == 2) {
                    Vec<PMove> moves = {{result_reg(i->ops[0], nullptr), loc_of(i->ops[0]), i->ops[0]},
                                        {result_reg(i->ops[0], i->ops[1]), loc_of(i->ops[1]), i->ops[1]}};
                    parallel(moves);
                } else if (!i->ops.empty()) {
                    move(result_reg(i->ops[0], nullptr), loc_of(i->ops[0]), i->ops[0]);
                }
                return epilogue();""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    void value(Inst* i) {
        if (skip_[i->id] != Fold::None || !live(i)) return;
        if (i->op == Op::FConst) {
            u32 d = D(i, FS0);
            fp_const(i, d);
            return done(i, d);
        }
        u32 d = D(i, S0);
        remat(i, d);
        done(i, d);
    }""",
    """    void value(Inst* i) {
        if (skip_[i->id] != Fold::None || !live(i)) return;
        if (is_obj_tls_call(i)) {
            save_before_call(i);
            u32 d = D(i, S0);
            if constexpr (target_os_macos) {
                out_.data.push_back({u32(a_.pos()), i32(i->imm), 0, false, RelocKind::A64TlvPage21});
                a_.ins(0x90000000u | X0);
                out_.data.push_back({u32(a_.pos()), i32(i->imm), 0, false, RelocKind::A64TlvLo12});
                a_.ins(ldst_uimm(3, 1, false, X0, X0, 0));
                a_.ins(ldst_uimm(3, 1, false, S1, X0, 0));
                a_.ins(blr(S1));
                if (d != X0) a_.ins(mov_reg(1, d, X0));
            } else {
                out_.data.push_back({u32(a_.pos()), i32(i->imm), 0, false, RelocKind::A64TlsDescPage21});
                a_.ins(0x90000000u | X0);
                out_.data.push_back({u32(a_.pos()), i32(i->imm), 0, false, RelocKind::A64TlsDescLo12});
                a_.ins(ldst_uimm(3, 1, false, 1, X0, 0));
                out_.data.push_back({u32(a_.pos()), i32(i->imm), 0, false, RelocKind::A64TlsDescAdd});
                a_.ins(add_imm(1, X0, X0, 0));
                out_.data.push_back({u32(a_.pos()), i32(i->imm), 0, false, RelocKind::A64TlsDescCall});
                a_.ins(blr(1));
                a_.ins(mrs_tpidr(1));
                a_.ins(add_reg(1, d, 1, X0));
            }
            done(i, d);
            restore_after_call(i);
            return;
        }
        if (i->op == Op::FConst) {
            u32 d = D(i, FS0);
            fp_const(i, d);
            return done(i, d);
        }
        u32 d = D(i, S0);
        remat(i, d);
        done(i, d);
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    void entry_moves() {
        Vec<Inst*> args(f_.params.size(), nullptr);
        for (Inst* i : f_.blocks[0]->insts)
            if (i->op == Op::Arg && !i->dead && usize(i->imm) < args.size() && live(i)) args[i->imm] = i;
        Vec<PMove> moves;
        Vec<Pair<Inst*, i32>> stack;
        u32 n[3] = {};
        for (usize k = 0; k < f_.params.size(); ++k) {
            bool fp = in_v(f_.params[k]);
            i32 r = next_arg(fp, n);
            if (!args[k]) continue;
            if (r >= 0) moves.push_back({loc_[args[k]->id], fp ? V + r : r, args[k]});
            else stack.push_back({args[k], -1 - r});
        }
        parallel(moves);
        for (auto [arg, k] : stack) {
            i32 l = loc_[arg->id];
            u32 r = l >= V ? u32(l - V) : l >= 0 ? u32(l) : S0;
            mem_access(3, 1, l >= V, r, record_ ? FP : SP, i64(upper_ + (record_ ? 0 : lower_)) + 8 * k);
            if (l < 0) mem_access(3, 0, false, S0, SP, slot_off(l));
        }
    }""",
    """    void entry_moves() {
        Vec<Inst*> args(f_.params.size(), nullptr);
        for (Inst* i : f_.blocks[0]->insts)
            if (i->op == Op::Arg && !i->dead && usize(i->imm) < args.size() && live(i)) args[i->imm] = i;
        bool pack_narrow = target_os_macos && mod_.object_mode;
        Vec<PMove> moves;
        struct StackArg { Inst* inst; i32 off; u32 size; };
        Vec<StackArg> stack;
        A64ArgCursor ac;
        for (usize k = 0; k < f_.params.size(); ++k) {
            A64ArgLoc al = next_a64_arg(f_.params[k], a64_param_flags(&f_, k), pack_narrow, ac);
            if (!args[k]) continue;
            if (al.reg >= 0) moves.push_back({loc_[args[k]->id], al.reg, args[k]});
            else stack.push_back({args[k], al.stack_off, al.size});
        }
        parallel(moves);
        for (auto sa : stack) {
            i32 l = loc_[sa.inst->id];
            bool fp = l >= V || in_v(sa.inst->ty);
            u32 r = l >= V ? u32(l - V) : l >= 0 ? u32(l) : (fp ? FS0 : S0);
            u32 raw_sz = a64_size_log2(sa.size);
            u32 ssz = fp ? ((sa.size == 4) ? 2 : (sa.size == 16 ? 4 : 3)) : raw_sz;
            mem_access(ssz, 1, fp, r, record_ ? FP : SP, i64(upper_ + (record_ ? 0 : lower_)) + sa.off);
            if (l < 0) mem_access(ssz == 4 ? 4 : 3, 0, fp, r, SP, slot_off(l));
        }
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """                bool segs = !seg_at_.empty() && !seg_at_[i->id].empty();
                if (segs) segments_before(i);
                inst(i);""",
    """                if (dbg_ && out_.dbg && usize(i->id) < f_.lines.size() && f_.lines[i->id]) {
                    u32 off = u32(a_.pos()), lid = f_.lines[i->id];
                    if (out_.dbg->lines.empty() || out_.dbg->lines.back().second != lid)
                        out_.dbg->lines.push_back({off, lid});
                }
                bool segs = !seg_at_.empty() && !seg_at_[i->id].empty();
                if (segs) segments_before(i);
                inst(i);""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """        for (const Fix& x : fixes_) {
            i64 off = i64(block_pos_[x.block]) - i64(x.at);
            if (x.bits == 32 && !pie_output) out_.code_words.push_back({u32(x.at), u32(block_pos_[x.block])});
            else if (x.bits == 32) a_.set(x.at, u32(block_pos_[x.block] - x.word));
            else if (x.bits == 26) a_.set(x.at, x.word | b(off));
            else if (off >= -(i64{2} << x.bits) && off < (i64{2} << x.bits)) a_.set(x.at, x.word | (u32(off >> 2) & ((1u << x.bits) - 1)) << 5);
            else out_of_range = true;
        }
    }""",
    """        for (const Fix& x : fixes_) {
            i64 off = i64(block_pos_[x.block]) - i64(x.at);
            if (x.bits == 32 && !pie_output) out_.code_words.push_back({u32(x.at), u32(block_pos_[x.block])});
            else if (x.bits == 32) a_.set(x.at, u32(block_pos_[x.block] - x.word));
            else if (x.bits == 26) a_.set(x.at, x.word | b(off));
            else if (off >= -(i64{2} << x.bits) && off < (i64{2} << x.bits)) a_.set(x.at, x.word | (u32(off >> 2) & ((1u << x.bits) - 1)) << 5);
            else out_of_range = true;
        }
        if (has_eh_ && out_.dbg && !pending_eh_sites_.empty()) {
            out_.dbg->eh_sites.reserve(pending_eh_sites_.size());
            for (const PendingEhSite& pe : pending_eh_sites_) {
                u32 lp_off = u32(block_pos_[fwd_[pe.lp->id]->id]);
                out_.dbg->eh_sites.push_back({pe.call_start, pe.call_end, lp_off, pe.kind});
            }
            std::sort(out_.dbg->eh_sites.begin(), out_.dbg->eh_sites.end(),
                      [](const FuncDebug::EhSite& a, const FuncDebug::EhSite& b) { return a.call_start < b.call_start; });
        }
    }""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """void generate(Function* f, const Module& m, FuncCode& out, bool optimized, bool keep_fp) {
    codegen_fn = f->name.c_str();
    if (emit_handwritten(f, m, out)) return;
    if (f->naked_asm)
        for (const Inst* i : insts_of(*f))
            if (is_asm(i, AsmOp::NakedBlob)) {
                const auto& bytes = m.strings[asm_arg(i)];
                if (bytes.size() % 4) fatal("a64: the assembly in {} is not whole instructions", codegen_fn);
                out.a.code.resize(bytes.size() / 4);
                if (!bytes.empty()) std::memcpy(out.a.code.data(), bytes.data(), bytes.size());
                return;
            }
    for (int attempt = 0; attempt < 3; ++attempt) {
        FuncGen g(*f, m, out, optimized, keep_fp, attempt == 2, attempt == 0);
        g.run();
        if (!g.out_of_range) return;
        out.a.code.clear(), out.data.clear(), out.calls.clear(), out.code_words.clear();
    }
    fatal("internal: a64: branches of {} do not reach", codegen_fn);
}""",
    """void generate(Function* f, const Module& m, FuncCode& out, bool optimized, bool keep_fp, bool emit_debug = false, bool emit_unwind = false) {
    codegen_fn = f->name.c_str();
    if (!m.object_mode && emit_handwritten(f, m, out)) return;
    if (f->naked_asm)
        for (const Inst* i : insts_of(*f))
            if (is_asm(i, AsmOp::NakedBlob)) {
                const auto& bytes = m.strings[asm_arg(i)];
                if (bytes.size() % 4) fatal("a64: the assembly in {} is not whole instructions", codegen_fn);
                out.a.code.resize(bytes.size() / 4);
                if (!bytes.empty()) std::memcpy(out.a.code.data(), bytes.data(), bytes.size());
                return;
            }
    for (int attempt = 0; attempt < 3; ++attempt) {
        FuncGen g(*f, m, out, optimized, keep_fp, attempt == 2, attempt == 0, emit_debug, emit_unwind);
        g.run();
        if (!g.out_of_range) return;
        out.a.code.clear(), out.data.clear(), out.calls.clear(), out.code_words.clear();
        out.dbg.reset();
    }
    fatal("internal: a64: branches of {} do not reach", codegen_fn);
}""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """struct ExecutableState {
    FuncCode entry;
    i32 tcb = -1;
};""",
    """struct ExecutableState {
    FuncCode entry;
    i32 tcb = -1;
    Vec<u32> text;
    LinkImage link;
};""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """void Executable::begin(IR::Module& m) {
    m_ = &m;
    A64Asm& a = s_->entry.a;
    pie_output = target_os_macos || opts_.pie;""",
    """void Executable::begin(IR::Module& m) {
    m_ = &m;
    A64Asm& a = s_->entry.a;
    pie_output = target_os_macos || opts_.pie || m.object_mode;
    if (m.object_mode) return;""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """void Executable::take(IR::Function& f) {
    auto* code = new FuncCode;
    f.code = code;
    generate(&f, *m_, *code, opts_.optimize, target_os_macos || opts_.debug || opts_.frame_pointer);
}""",
    """void Executable::take(IR::Function& f) {
    auto* code = new FuncCode;
    f.code = code;
    bool keep_fp = target_os_macos || opts_.debug || opts_.unwind_tables || opts_.frame_pointer || has_eh_edges(f);
    generate(&f, *m_, *code, opts_.optimize, keep_fp, opts_.debug, opts_.unwind_tables || has_eh_edges(f));
}""",
)

patch(
    "src/arch/a64/codegen.cpp",
    """    link.code = reinterpret_cast<u8*>(text.data()), link.code_size = text.size() * 4;
    write_executable(path, link, m);
}""",
    """    link.code = reinterpret_cast<u8*>(text.data()), link.code_size = text.size() * 4;
    write_executable(path, link, m);
}

const LinkImage& Executable::finish_image() {
    IR::Module& m = *m_;
    LinkImage& link = s_->link;
    link = LinkImage{};
    link.tcb = s_->tcb;
    link.debug = opts_.debug;
    link.unwind_tables = opts_.unwind_tables;
    link.input = opts_.input;
    link.cxx = opts_.cxx;
    link.symbols = opts_.symbols;
    link.pie = true;
    Vec<u32>& text = s_->text;
    text.clear();
    auto add = [&](usize base, const Vec<DataFix>& data, const Vec<CallFix>& calls, const IR::Function* f) {
        for (const DataFix& d : data) {
            i32 index = d.index < 0 && !d.is_string ? f->local_const_globals[-1 - d.index] : d.index;
            link.relocs.push_back({u32(base + d.at), d.kind, d.is_string, index, d.addend});
        }
        for (const CallFix& c : calls)
            link.relocs.push_back({u32(base + c.at), RelocKind::A64Call26, false, -1, 0, c.target});
    };
    for (const Function* f : m.funcs)
        if (const auto* fc = static_cast<const FuncCode*>(f->code); fc && !fc->a.code.empty())
            link.code_align = max(link.code_align, f->align);
    for (usize k = 0; k < m.funcs.size(); ++k) {
        Unique<FuncCode> owned(static_cast<FuncCode*>(m.funcs[k]->code));
        m.funcs[k]->code = nullptr;
        if (!owned) continue;
        FuncCode& fc = *owned;
        if (fc.a.code.empty()) continue;
        u32 al = max<u32>(16, m.funcs[k]->align);
        usize base = (text.size() * 4 + al - 1) & ~usize(al - 1);
        while (text.size() * 4 < base) text.push_back(nop());
        m.funcs[k]->text_pos = i64(base);
        u32 span_size = u32(fc.a.code.size() * 4);
        text.insert(text.end(), fc.a.code.begin(), fc.a.code.end());
        add(base, fc.data, fc.calls, m.funcs[k]);
        link.func_spans.push_back({m.funcs[k], nullptr, u32(base), span_size, 0, al});
        if (link.debug || link.unwind_tables || fc.dbg) {
            FuncDebug d = fc.dbg ? std::move(*fc.dbg) : FuncDebug();
            d.func = m.funcs[k];
            d.start = u32(base);
            d.entry = u32(base);
            d.end = u32(base + span_size);
            for (auto& l : d.lines) l.first += u32(base);
            for (CfiRow& r : d.cfi) r.at += u32(base);
            for (auto& e : d.eh_sites) {
                e.call_start += u32(base);
                e.call_end += u32(base);
                e.lp_offset += u32(base);
            }
            link.funcs.push_back(std::move(d));
        }
    }
    link.code = reinterpret_cast<u8*>(text.data());
    link.code_size = text.size() * 4;
    return link;
}""",
)

# 22b. src/support/support.cpp: guard Linux-only MADV_HUGEPAGE and sched_getaffinity for macOS Clang build
patch(
    "src/support/support.cpp",
    "    madvise(reinterpret_cast<void*>(aligned), len, MADV_HUGEPAGE);\n",
    "#ifdef MADV_HUGEPAGE\n    madvise(reinterpret_cast<void*>(aligned), len, MADV_HUGEPAGE);\n#endif\n",
)
patch(
    "src/support/support.cpp",
    """        CpuMask m{};
        int cpus = 0, cores = 0;
        if (sched_getaffinity(0, sizeof m, reinterpret_cast<cpu_set_t*>(m.data())) == 0) {""",
    """        CpuMask m{};
        int cpus = 0, cores = 0;
#if defined(__linux__)
        if (sched_getaffinity(0, sizeof m, reinterpret_cast<cpu_set_t*>(m.data())) == 0) {""",
)
patch(
    "src/support/support.cpp",
    """            cores = per_core > 1 ? (cpus + per_core - 1) / per_core : cpus;
        }
        if (cpus <= 0) cores = cpus = int(std::thread::hardware_concurrency());""",
    """            cores = per_core > 1 ? (cpus + per_core - 1) / per_core : cpus;
        }
#endif
        if (cpus <= 0) cores = cpus = int(std::thread::hardware_concurrency());""",
)

# 23. src/ir/memory.cpp: clamp MemCopy/merge_scalar_allocas vector width to target_vector_bits
# so AArch64 (128-bit NEON) never synthesizes Ty::V256 / Ty::V512 loads, stores, or VConsts.
patch(
    "src/ir/memory.cpp",
    "            for (u8 vk = 1; vk <= 3; ++vk) {\n",
    "            u8 max_vk = target_vector_bits >= 512 ? 3 : target_vector_bits >= 256 ? 2 : 1;\n            for (u8 vk = 1; vk <= max_vk; ++vk) {\n",
)
patch(
    "src/ir/memory.cpp",
    """            bool vec = target_has_vec128_int && m->align() >= 16 && m->imm % m->align() == 0;
            Ty vt = m->align() == 64 ? Ty::V512 : m->align() == 32 ? Ty::V256 : Ty::V128;""",
    """            u64 vstep = min<u64>(m->align(), target_vector_bits / 8);
            bool vec = target_has_vec128_int && vstep >= 16 && m->imm % vstep == 0;
            Ty vt = vstep == 64 ? Ty::V512 : vstep == 32 ? Ty::V256 : Ty::V128;""",
)
patch(
    "src/ir/memory.cpp",
    "                i64 w = vec             ? m->align()\n",
    "                i64 w = vec             ? i64(vstep)\n",
)
patch(
    "src/ir/memory.cpp",
    """    for (const Acc& x : acc) {
        i64 w = width[x.a->id], s = ty_size(x.i->mem);
        if (w > 0 && x.i->op == Op::Store && !is_ivec_ty(x.i->mem)
            && (s < 2 || w == 64 || (w == 32 && (s < 4 || !(isa & Avx2)))))
            width[x.a->id] = -1;
    }""",
    """    for (const Acc& x : acc) {
        i64 w = width[x.a->id], s = ty_size(x.i->mem);
        if (w > i64(target_vector_bits / 8)) width[x.a->id] = -1;
        else if (w > 0 && x.i->op == Op::Store && !is_ivec_ty(x.i->mem)
            && (s < 2 || w == 64 || (w == 32 && (s < 4 || !(isa & Avx2)))))
            width[x.a->id] = -1;
    }""",
)

# 24. src/support/sanity.h: allow Apple Clang 17+ (Xcode 16.3+, based on LLVM 19 with C++23 deducing this)
patch(
    "src/support/sanity.h",
    "#elif !defined(__FTLC__) && (defined(__clang__) ? __clang_major__ < 18 : __GNUC__ < 14)\n",
    "#elif !defined(__FTLC__) && (defined(__apple_build_version__) ? __clang_major__ < 17 : defined(__clang__) ? __clang_major__ < 18 : __GNUC__ < 14)\n",
)

# 25. src/arch/a64/codegen.cpp: fix O(K^2) unmemoized indexed()/scales() scans in FuncGen::analyze()
# (eliminates the ~235s compile-time cliff on functions with large Alloca / table init like moxcms).
patch(
    "src/arch/a64/codegen.cpp",
    """        auto indexed = [&](const Inst* a) {
            return optimized_ && any_of(uses_[a->id], [&](const Inst* u) {
                return u->op == Op::Add && u->ty == Ty::I64 && u->ops[0] == a && u->ops[1] != a && u->ops[1]->op != Op::Const;
            });
        };""",
    """        Vec<u8> indexed_cache(n, 0);
        auto indexed = [&](const Inst* a) -> bool {
            if (!optimized_) return false;
            u8& c = indexed_cache[a->id];
            if (c) return c == 2;
            bool r = any_of(uses_[a->id], [&](const Inst* u) {
                return u->op == Op::Add && u->ty == Ty::I64 && u->ops[0] == a && u->ops[1] != a && u->ops[1]->op != Op::Const;
            });
            c = r ? 2 : 1;
            return r;
        };""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """                for (Inst* o : i->ops)
                    if (made_in_place(o)) skip_[o->id] = Fold::Remat;
                if (made_in_place(i)""",
    """                for (Inst* o : i->ops)
                    if (skip_[o->id] == Fold::None && made_in_place(o)) skip_[o->id] = Fold::Remat;
                if (skip_[i->id] == Fold::None && made_in_place(i)""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """        for (Block* b : f_.blocks)
            for (Inst* i : b->insts) {
                if (i->dead || i->op != Op::Add || i->ty != Ty::I64) continue;""",
    """        Vec<u8> scales_bad(n, 0);
        for (Block* b : f_.blocks)
            for (Inst* i : b->insts) {
                if (i->dead || i->op != Op::Add || i->ty != Ty::I64) continue;""",
)
patch(
    "src/arch/a64/codegen.cpp",
    """                auto scales = [&](const Inst* s) {
                    return s->op == Op::Shl && s->ops[1]->op == Op::Const && s->ops[0] != s && std::ranges::all_of(uses_[s->id], [&](const Inst* a) {
                        return a->op == Op::Add && a->ty == Ty::I64 && a->ops[1] == s && a->ops[0] != s && !uses_[a->id].empty()
                            && skip_[a->ops[0]->id] == Fold::None
                            && std::ranges::all_of(uses_[a->id], [&](Inst* u) { return mem_user(u, a) && i64(access_log2(u)) == s->ops[1]->imm; });
                    });
                };""",
    """                auto scales = [&](const Inst* s) -> bool {
                    if (scales_bad[s->id]) return false;
                    bool ok = s->op == Op::Shl && s->ops[1]->op == Op::Const && s->ops[0] != s && std::ranges::all_of(uses_[s->id], [&](const Inst* a) {
                        return a->op == Op::Add && a->ty == Ty::I64 && a->ops[1] == s && a->ops[0] != s && !uses_[a->id].empty()
                            && skip_[a->ops[0]->id] == Fold::None
                            && std::ranges::all_of(uses_[a->id], [&](Inst* u) { return mem_user(u, a) && i64(access_log2(u)) == s->ops[1]->imm; });
                    });
                    if (!ok) scales_bad[s->id] = 1;
                    return ok;
                };""",
)

# 26. src/arch/a64/neon_form.h: add exact TBL.16B (opc=14), PMULL.1Q (opc=15),
# and general 2-reg misc unary NEON (opc=24) under vop_neon kind=3.
patch(
    "src/arch/a64/neon_form.h",
    """            if (opc == 13) return {F::MulHigh, u8(size), 0, u != 0};
            if (opc == 10) return {F::DupLane, u8(size)};""",
    """            if (opc == 13) return {F::MulHigh, u8(size), 0, u != 0};
            if (opc == 14) return {F::Bin, 0, 0, false, 0x4E000000u};
            if (opc == 15) return {F::Bin, 0, 0, false, 0x0EE0E000u};
            if (opc == 24) {
                u32 imm = u32(enc >> vop_imm_shift) & 255;
                return {F::Across, u8(size), 0, u != 0, 0x0E210800u | ((imm >> 5) & 1) << 30 | u << 29 | size << 22 | (imm & 31) << 12};
            }
            if (opc == 10) return {F::DupLane, u8(size)};""",
)

# 27. src/arch/a64/codegen.cpp: allow Ty::V128 + mem==Ty::F64 in vector() for f64x2 NEON ops.
patch(
    "src/arch/a64/codegen.cpp",
    """        bool f32 = i->ty == Ty::V128 && i->mem == Ty::F32, lanes = f32 || i->ty == Ty::V2F64;
        u32 d = D(i, FS0), dbl = !f32;""",
    """        bool f32 = i->ty == Ty::V128 && i->mem == Ty::F32, f64 = i->ty == Ty::V2F64 || (i->ty == Ty::V128 && i->mem == Ty::F64), lanes = f32 || f64;
        u32 d = D(i, FS0), dbl = f64;""",
)

# 28. src/arch/a64/codegen.cpp: emit ARMv8 CRC32* instructions for Op::GOp (gated by caller on +crc / Apple Silicon).
patch(
    "src/arch/a64/codegen.cpp",
    """            case Op::GlobalAddr:
            case Op::StrAddr: return value(i);
            case Op::Add:  case Op::Sub:  case Op::Mul:   case Op::SDiv:""",
    """            case Op::GlobalAddr:
            case Op::StrAddr: return value(i);
            case Op::GOp: {
                if (!live(i)) return;
                u32 d = D(i, S0), rn = R(i->ops[0], S0), rm = R(i->ops[1], S1);
                u32 sz = u32(i->imm) & 3u, is_c = (u32(i->imm) >> 2) & 1u;
                a_.ins(0x1AC04000u | u32(sz == 3) << 31 | is_c << 12 | sz << 10 | rm << 16 | rn << 5 | d);
                return done(i, d);
            }
            case Op::Add:  case Op::Sub:  case Op::Mul:   case Op::SDiv:""",
)

# 29. src/ir/extend.cpp: fix drop_undemanded_extensions zero-demand miscompile on Ty::I8/Ty::I16.
#     Ty::I8 and Ty::I16 values live in 32-bit machine registers; full() returning 0ull and
#     skipping I8/I16 operands left dem[u->id]==0, deleting needed Op::ZExt8/Op::ZExt16 before shifts.
#     Returning 0xffffffffull preserves upper-bit demand while still dropping truly dead extensions.
patch(
    "src/ir/extend.cpp",
    "    auto full = [](const Inst* v) { return v->ty == Ty::I64 ? ~0ull : v->ty == Ty::I32 ? 0xffffffffull : 0ull; };",
    "    auto full = [](const Inst* v) { return v->ty == Ty::I64 ? ~0ull : (v->ty == Ty::I32 || v->ty == Ty::I16 || v->ty == Ty::I8) ? 0xffffffffull : 0ull; };",
)
patch(
    "src/ir/extend.cpp",
    "            if (id >= n || (o->ty != Ty::I32 && o->ty != Ty::I64)) continue;",
    "            if (id >= n || (o->ty != Ty::I8 && o->ty != Ty::I16 && o->ty != Ty::I32 && o->ty != Ty::I64)) continue;",
)

print("All FTLC object-mode backend patches applied cleanly!")
