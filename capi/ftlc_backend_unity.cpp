// Standalone unity build of FTLC 0.5.7 IR optimizer + x86-64 codegen + C API
// Zero C++ frontend, zero parser, zero libimage, zero rtmemo bloat.

#include "targets.h"
#include "support/support.cpp"
#include "ir/x86_vops.h"
#if defined(FTL_ARCH_A64)
#include "ir/neon_vops.h"
#endif

// IR optimizer & CFG passes (exact backend subset from src/unity.cpp, minus ir/lower.cpp)
#include "ir/print.cpp"
#include "ir/cfg.cpp"
#include "ir/alias.cpp"
#include "ir/mem2reg.cpp"
#include "ir/simplify.cpp"
#include "ir/lvn.cpp"
#include "ir/licm.cpp"
#if defined(FTL_ARCH_A64)
#include "arch/a64/loopcarry.cpp"
#endif
#include "ir/memory.cpp"
#include "ir/builtins.cpp"
#include "ir/branches.cpp"
#include "ir/ranges.cpp"
#include "ir/constants.cpp"
#include "ir/state_threads.cpp"
#include "ir/value_tables.cpp"
#include "ir/register_args.cpp"
#include "ir/prepare_codegen.cpp"
#include "ir/pipeline.cpp"
#include "ir/inline.cpp"
#include "ir/coroutines.cpp"
#include "ir/tailrec.cpp"
#include "ir/ifconvert.cpp"
#include "ir/condchain.cpp"
#include "ir/switch.cpp"
#include "ir/jumpthread.cpp"
#include "ir/exception_flag.cpp"
#include "ir/bitloop.cpp"
#include "ir/unroll_jam.cpp"
#include "ir/widen.cpp"
#include "ir/vectorize_lanes.cpp"
#include "ir/vectorize.cpp"
#include "ir/vectorize_permute.cpp"
#include "ir/promote.cpp"
#include "ir/loadpromote.cpp"
#include "ir/vector_buffers.cpp"
#include "ir/unroll.cpp"
#include "ir/slp.cpp"
#include "ir/narrow.cpp"
#include "ir/storemerge.cpp"
#include "ir/dse.cpp"
#include "ir/extend.cpp"
#include "ir/reassoc.cpp"
#include "ir/unswitch.cpp"
#include "ir/profile.cpp"

// Register allocator + architecture code generator
#if defined(FTL_ARCH_A64)
#include "ir/target_ops.cpp"
#endif
#include "backend/regalloc.cpp"
#if defined(FTL_ARCH_A64)
#include "arch/a64/codegen.cpp"
#else
#include "arch/x64/codegen.cpp"
#endif

// Minimal stubs for symbols referenced by codegen.cpp when built without elf.cpp/rtmemo/facts
namespace Ftl::Backend {
FuncCodeCache* func_code_cache = nullptr;
StartFixups start_fixups(const LinkImage&, const IR::Module&) {
    return {};
}
usize text_start(const LinkImage&) {
    return 0;
}
void write_executable(const char*, LinkImage&, IR::Module&) {
    std::abort();
}
Vec<Pair<const char*, String>> dwarf_sections(
    const LinkImage&, u64, const IR::Module&, const Vec<u64>&
) {
    return {};
}
} // namespace Ftl::Backend

namespace Ftl::IR::Facts {
bool on = false;
void optimized(const Module&, const Function&) {}
void inlined(const Function&, const Function&, const Inst*) {}
void not_inlined(const Function&, const Function&, const Inst*, const char*) {}
void not_inlined(const Function&, const Function&, const Inst*, const SizeRefusal&) {}
void loops_seen(const Function&) {}
void vectorized(const Function&, const Block*, const char*) {}
void not_vectorized(const Function&, const Block*, const char*, const char*, const Inst*) {}
} // namespace Ftl::IR::Facts

// C ABI wrapper
#include "ftlc_backend_capi.cpp"
