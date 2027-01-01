use crate::abi;
use crate::mir_lower::{FnCx, Val};
use ftlc_sys::{FtlcInst, Ty as FtlcTy};
use rustc_ast::{InlineAsmOptions, InlineAsmTemplatePiece};
use rustc_target::asm::{InlineAsmReg, InlineAsmRegClass, InlineAsmRegOrRegClass};
use rustc_middle::mir::{self, InlineAsmOperand, Place};
use rustc_middle::ty::layout::TyAndLayout;
use rustc_middle::ty::{Instance, Ty};
use rustc_session::Session;
use rustc_target::spec::Arch;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PhysReg {
    // x86_64 GPRs (0..16)
    X64Gpr(u8),
    // x86_64 XMM regs (0..16)
    X64Xmm(u8),
    // AArch64 GPRs (0..31)
    A64Gpr(u8),
    // AArch64 VRegs (0..32)
    A64Vec(u8),
}

impl PhysReg {
    fn is_gpr(self) -> bool {
        matches!(self, PhysReg::X64Gpr(_) | PhysReg::A64Gpr(_))
    }

    fn is_x64_callee_saved(self) -> bool {
        // rbx=3, rbp=5, r12=12, r13=13, r14=14, r15=15
        matches!(self, PhysReg::X64Gpr(3 | 5 | 12 | 13 | 14 | 15))
    }

    fn is_a64_callee_saved_gpr(self) -> bool {
        matches!(self, PhysReg::A64Gpr(19..=28))
    }

    fn is_a64_callee_saved_vec(self) -> bool {
        matches!(self, PhysReg::A64Vec(8..=15))
    }
}

const X64_RAX: u8 = 0;
const X64_RCX: u8 = 1;
const X64_RDX: u8 = 2;
const X64_RBX: u8 = 3;
const X64_RBP: u8 = 5;
const X64_RSI: u8 = 6;
const X64_RDI: u8 = 7;
const X64_R8: u8 = 8;
const X64_R9: u8 = 9;
const X64_R10: u8 = 10;
const X64_R11: u8 = 11;
const X64_R12: u8 = 12;
const X64_R13: u8 = 13;
const X64_R14: u8 = 14;
const X64_R15: u8 = 15;

const X64_GPR64: [&str; 16] = [
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi",
    "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15",
];
const X64_GPR32: [&str; 16] = [
    "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi",
    "r8d", "r9d", "r10d", "r11d", "r12d", "r13d", "r14d", "r15d",
];
const X64_GPR16: [&str; 16] = [
    "ax", "cx", "dx", "bx", "sp", "bp", "si", "di",
    "r8w", "r9w", "r10w", "r11w", "r12w", "r13w", "r14w", "r15w",
];
const X64_GPR8L: [&str; 16] = [
    "al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil",
    "r8b", "r9b", "r10b", "r11b", "r12b", "r13b", "r14b", "r15b",
];

fn x64_reg_name(reg: PhysReg, modifier: Option<char>, byte_size: u64, att_syntax: bool) -> String {
    let raw = match reg {
        PhysReg::X64Gpr(idx) => {
            let i = idx as usize;
            match modifier {
                Some('r') => X64_GPR64[i].to_string(),
                Some('e') => X64_GPR32[i].to_string(),
                Some('w') => X64_GPR16[i].to_string(),
                Some('l') => X64_GPR8L[i].to_string(),
                Some('h') => match idx {
                    X64_RAX => "ah".to_string(),
                    X64_RCX => "ch".to_string(),
                    X64_RDX => "dh".to_string(),
                    X64_RBX => "bh".to_string(),
                    _ => panic!("invalid x86_64 `:h` modifier on register {}", X64_GPR64[i]),
                },
                Some(other) => panic!("unsupported x86_64 asm register modifier `:{other}`"),
                None => match byte_size {
                    1 => X64_GPR8L[i].to_string(),
                    2 => X64_GPR16[i].to_string(),
                    4 => X64_GPR32[i].to_string(),
                    _ => X64_GPR64[i].to_string(),
                },
            }
        }
        PhysReg::X64Xmm(idx) => match modifier {
            Some('y') => format!("ymm{idx}"),
            Some('z') => format!("zmm{idx}"),
            Some('x') | None => format!("xmm{idx}"),
            Some(other) => panic!("unsupported x86_64 xmm asm register modifier `:{other}`"),
        },
        _ => unreachable!(),
    };
    if att_syntax {
        format!("%{raw}")
    } else {
        raw
    }
}

fn a64_reg_name(reg: PhysReg, modifier: Option<char>, byte_size: u64) -> String {
    match reg {
        PhysReg::A64Gpr(idx) => match modifier {
            Some('w') => format!("w{idx}"),
            Some('x') => format!("x{idx}"),
            Some(other) => panic!("unsupported aarch64 asm register modifier `:{other}`"),
            None => {
                if byte_size > 0 && byte_size <= 4 {
                    format!("w{idx}")
                } else {
                    format!("x{idx}")
                }
            }
        },
        PhysReg::A64Vec(idx) => match modifier {
            Some('v') => format!("v{idx}"),
            Some('q') => format!("q{idx}"),
            Some('d') => format!("d{idx}"),
            Some('s') => format!("s{idx}"),
            Some('h') => format!("h{idx}"),
            Some('b') => format!("b{idx}"),
            Some(other) => panic!("unsupported aarch64 vector asm register modifier `:{other}`"),
            None => match byte_size {
                1 => format!("b{idx}"),
                2 => format!("h{idx}"),
                4 => format!("s{idx}"),
                8 => format!("d{idx}"),
                _ => format!("q{idx}"),
            },
        },
        _ => unreachable!(),
    }
}

fn parse_pinned_reg(reg: InlineAsmReg, is_aarch64: bool) -> PhysReg {
    let s = reg.name().to_string();
    if !is_aarch64 {
        let lower = s.to_ascii_lowercase();
        let gpr = match lower.as_str() {
            "ax" | "rax" | "eax" | "al" | "ah" => Some(X64_RAX),
            "cx" | "rcx" | "ecx" | "cl" | "ch" => Some(X64_RCX),
            "dx" | "rdx" | "edx" | "dl" | "dh" => Some(X64_RDX),
            "bx" | "rbx" | "ebx" | "bl" | "bh" => Some(X64_RBX),
            "bp" | "rbp" | "ebp" | "bpl" => Some(X64_RBP),
            "si" | "rsi" | "esi" | "sil" => Some(X64_RSI),
            "di" | "rdi" | "edi" | "dil" => Some(X64_RDI),
            "r8" | "r8d" | "r8w" | "r8b" => Some(X64_R8),
            "r9" | "r9d" | "r9w" | "r9b" => Some(X64_R9),
            "r10" | "r10d" | "r10w" | "r10b" => Some(X64_R10),
            "r11" | "r11d" | "r11w" | "r11b" => Some(X64_R11),
            "r12" | "r12d" | "r12w" | "r12b" => Some(X64_R12),
            "r13" | "r13d" | "r13w" | "r13b" => Some(X64_R13),
            "r14" | "r14d" | "r14w" | "r14b" => Some(X64_R14),
            "r15" | "r15d" | "r15w" | "r15b" => Some(X64_R15),
            _ => None,
        };
        if let Some(i) = gpr {
            return PhysReg::X64Gpr(i);
        }
        if let Some(num) = lower
            .strip_prefix("xmm")
            .or_else(|| lower.strip_prefix("ymm"))
            .or_else(|| lower.strip_prefix("zmm"))
        {
            if let Ok(i) = num.parse::<u8>() {
                if i < 16 {
                    return PhysReg::X64Xmm(i);
                }
            }
        }
        panic!("unsupported pinned x86_64 InlineAsm register `{s}` in FTLC backend");
    } else {
        let lower = s.to_ascii_lowercase();
        if let Some(num) = lower.strip_prefix('x').or_else(|| lower.strip_prefix('w')) {
            if let Ok(i) = num.parse::<u8>() {
                if i <= 28 && i != 18 {
                    return PhysReg::A64Gpr(i);
                }
            }
        }
        if let Some(num) = lower
            .strip_prefix('v')
            .or_else(|| lower.strip_prefix('q'))
            .or_else(|| lower.strip_prefix('d'))
            .or_else(|| lower.strip_prefix('s'))
            .or_else(|| lower.strip_prefix('h'))
            .or_else(|| lower.strip_prefix('b'))
        {
            if let Ok(i) = num.parse::<u8>() {
                if i < 32 {
                    return PhysReg::A64Vec(i);
                }
            }
        }
        panic!("unsupported pinned aarch64 InlineAsm register `{s}` in FTLC backend");
    }
}

fn reg_class_pool(cls: InlineAsmRegClass, is_aarch64: bool) -> Vec<PhysReg> {
    let s = cls.name().to_string();
    if !is_aarch64 {
        match s.as_str() {
            "reg" => vec![
                PhysReg::X64Gpr(X64_RAX),
                PhysReg::X64Gpr(X64_RCX),
                PhysReg::X64Gpr(X64_RDX),
                PhysReg::X64Gpr(X64_RSI),
                PhysReg::X64Gpr(X64_R8),
                PhysReg::X64Gpr(X64_R9),
                PhysReg::X64Gpr(X64_R10),
                PhysReg::X64Gpr(X64_R11),
                PhysReg::X64Gpr(X64_RDI),
                PhysReg::X64Gpr(X64_RBX),
                PhysReg::X64Gpr(X64_R12),
                PhysReg::X64Gpr(X64_R13),
                PhysReg::X64Gpr(X64_R14),
                PhysReg::X64Gpr(X64_R15),
                PhysReg::X64Gpr(X64_RBP),
            ],
            "reg_abcd" => vec![
                PhysReg::X64Gpr(X64_RAX),
                PhysReg::X64Gpr(X64_RCX),
                PhysReg::X64Gpr(X64_RDX),
                PhysReg::X64Gpr(X64_RBX),
            ],
            "reg_byte" => vec![
                PhysReg::X64Gpr(X64_RAX),
                PhysReg::X64Gpr(X64_RCX),
                PhysReg::X64Gpr(X64_RDX),
                PhysReg::X64Gpr(X64_RBX),
                PhysReg::X64Gpr(X64_RSI),
                PhysReg::X64Gpr(X64_RDI),
                PhysReg::X64Gpr(X64_R8),
                PhysReg::X64Gpr(X64_R9),
                PhysReg::X64Gpr(X64_R10),
                PhysReg::X64Gpr(X64_R11),
                PhysReg::X64Gpr(X64_R12),
                PhysReg::X64Gpr(X64_R13),
                PhysReg::X64Gpr(X64_R14),
                PhysReg::X64Gpr(X64_R15),
                PhysReg::X64Gpr(X64_RBP),
            ],
            "xmm_reg" | "ymm_reg" | "zmm_reg" => (0u8..16).map(PhysReg::X64Xmm).collect(),
            other => panic!("unsupported x86_64 InlineAsm register class `{other}` in FTLC backend"),
        }
    } else {
        match s.as_str() {
            "reg" => (1u8..=17)
                .chain(std::iter::once(0u8))
                .chain(19u8..=28)
                .map(PhysReg::A64Gpr)
                .collect(),
            "vreg" => (0u8..=7)
                .chain(16u8..=31)
                .chain(8u8..=15)
                .map(PhysReg::A64Vec)
                .collect(),
            "vreg_low16" => (0u8..=7)
                .chain(8u8..=15)
                .map(PhysReg::A64Vec)
                .collect(),
            other => panic!("unsupported aarch64 InlineAsm register class `{other}` in FTLC backend"),
        }
    }
}

enum OpKind<'tcx> {
    In {
        reg_spec: InlineAsmRegOrRegClass,
        value: mir::Operand<'tcx>,
        byte_size: u64,
        slot: usize,
        layout: TyAndLayout<'tcx>,
    },
    Out {
        reg_spec: InlineAsmRegOrRegClass,
        late: bool,
        place: Option<Place<'tcx>>,
        byte_size: u64,
        slot: Option<usize>,
    },
    InOut {
        reg_spec: InlineAsmRegOrRegClass,
        in_value: mir::Operand<'tcx>,
        out_place: Option<Place<'tcx>>,
        byte_size: u64,
        slot: usize,
        in_layout: TyAndLayout<'tcx>,
    },
    Const(String),
    Sym(String),
}

fn format_const_literal<'tcx>(fx: &FnCx<'_, 'tcx>, c: &mir::ConstOperand<'tcx>) -> String {
    let mc = fx.monomorphize(c.const_);
    let ty = fx.monomorphize(mc.ty());
    let bits = mc
        .try_eval_bits(fx.cx.tcx, fx.cx.typing_env())
        .unwrap_or_else(|| panic!("unsupported non-const InlineAsmOperand::Const `{mc:?}`"));
    match ty.kind() {
        rustc_middle::ty::TyKind::Int(it) => {
            let signed = match it {
                rustc_middle::ty::IntTy::I8 => bits as i8 as i128,
                rustc_middle::ty::IntTy::I16 => bits as i16 as i128,
                rustc_middle::ty::IntTy::I32 => bits as i32 as i128,
                rustc_middle::ty::IntTy::I64 => bits as i64 as i128,
                rustc_middle::ty::IntTy::I128 => bits as i128,
                rustc_middle::ty::IntTy::Isize => {
                    if fx.cx.tcx.data_layout.pointer_size().bytes() == 8 {
                        bits as i64 as i128
                    } else {
                        bits as i32 as i128
                    }
                }
            };
            format!("{signed}")
        }
        _ => format!("{bits}"),
    }
}

fn sym_mangled_name(fx: &FnCx<'_, '_>, sym: &str) -> String {
    if fx.cx.is_macos {
        format!("_{sym}")
    } else {
        sym.to_string()
    }
}

fn allocate_registers<'tcx>(ops: &[OpKind<'tcx>], is_aarch64: bool) -> Vec<Option<PhysReg>> {
    let mut assigned: Vec<Option<PhysReg>> = vec![None; ops.len()];
    let mut used: HashSet<PhysReg> = HashSet::new();

    // Pass 1: pinned registers.
    for (i, op) in ops.iter().enumerate() {
        let spec = match op {
            OpKind::In { reg_spec, .. }
            | OpKind::Out { reg_spec, .. }
            | OpKind::InOut { reg_spec, .. } => Some(*reg_spec),
            OpKind::Const(_) | OpKind::Sym(_) => None,
        };
        if let Some(InlineAsmRegOrRegClass::Reg(r)) = spec {
            let pr = parse_pinned_reg(r, is_aarch64);
            assigned[i] = Some(pr);
            used.insert(pr);
        }
    }

    // Pass 2: In, InOut, early Out (and scratch Out with late=false).
    for (i, op) in ops.iter().enumerate() {
        if assigned[i].is_some() {
            continue;
        }
        let spec = match op {
            OpKind::In { reg_spec, .. } | OpKind::InOut { reg_spec, .. } => Some(*reg_spec),
            OpKind::Out { reg_spec, late: false, .. } => Some(*reg_spec),
            _ => None,
        };
        if let Some(InlineAsmRegOrRegClass::RegClass(cls)) = spec {
            let pool = reg_class_pool(cls, is_aarch64);
            let picked = pool
                .into_iter()
                .find(|r| !used.contains(r))
                .unwrap_or_else(|| panic!("out of registers for InlineAsm class `{cls:?}`"));
            assigned[i] = Some(picked);
            used.insert(picked);
        }
    }

    // Pass 3: late Out (prefer unused reg; fall back to dead In-only reg in same class).
    let dead_in_regs: Vec<PhysReg> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| {
            if matches!(op, OpKind::In { .. }) {
                assigned[i]
            } else {
                None
            }
        })
        .collect();
    let mut reused_dead: HashSet<PhysReg> = HashSet::new();

    for (i, op) in ops.iter().enumerate() {
        if assigned[i].is_some() {
            continue;
        }
        if let OpKind::Out { reg_spec: InlineAsmRegOrRegClass::RegClass(cls), late: true, .. } = op
        {
            let pool = reg_class_pool(*cls, is_aarch64);
            let picked = pool
                .iter()
                .copied()
                .find(|r| !used.contains(r))
                .or_else(|| {
                    pool.into_iter()
                        .find(|r| dead_in_regs.contains(r) && !reused_dead.contains(r))
                })
                .unwrap_or_else(|| panic!("out of registers for lateout InlineAsm class `{cls:?}`"));
            assigned[i] = Some(picked);
            if used.contains(&picked) {
                reused_dead.insert(picked);
            } else {
                used.insert(picked);
            }
        }
    }

    assigned
}

fn operand_byte_size<'tcx>(op: &OpKind<'tcx>) -> u64 {
    match op {
        OpKind::In { byte_size, .. }
        | OpKind::Out { byte_size, .. }
        | OpKind::InOut { byte_size, .. } => *byte_size,
        OpKind::Const(_) | OpKind::Sym(_) => 0,
    }
}

fn store_operand_input<'tcx>(
    fx: &mut FnCx<'_, 'tcx>,
    ctx: *mut FtlcInst,
    slot: usize,
    value: &mir::Operand<'tcx>,
    layout: TyAndLayout<'tcx>,
    reg: PhysReg,
) {
    let off = (slot * 16) as i64;
    let slot_ptr = fx.emit_ptr_add(ctx, off);
    let (val, val_layout) = fx.lower_operand(value);
    if reg.is_gpr() {
        match val {
            Val::Scalar(inst, fty) => {
                let v64 = match fty {
                    FtlcTy::F32 => {
                        let i32v = unsafe {
                            (fx.api.emit_unop)(
                                fx.ftlc_fn,
                                fx.cur_bb,
                                ftlc_sys::UnOp::Bitcast as u8,
                                FtlcTy::I32 as u8,
                                inst,
                            )
                        };
                        fx.coerce_int(i32v, FtlcTy::I32, FtlcTy::I64, false)
                    }
                    FtlcTy::F64 => unsafe {
                        (fx.api.emit_unop)(
                            fx.ftlc_fn,
                            fx.cur_bb,
                            ftlc_sys::UnOp::Bitcast as u8,
                            FtlcTy::I64 as u8,
                            inst,
                        )
                    },
                    _ => fx.coerce_int(inst, fty, FtlcTy::I64, false),
                };
                fx.emit_store(FtlcTy::I64, slot_ptr, v64, 8);
            }
            Val::ByRef(p) => {
                let z = fx.emit_const(FtlcTy::I64, 0);
                fx.emit_store(FtlcTy::I64, slot_ptr, z, 8);
                let sz = val_layout.size.bytes().min(8) as i64;
                if sz > 0 {
                    fx.emit_memcopy(slot_ptr, p, sz, 1);
                }
            }
            Val::Zst => {
                let z = fx.emit_const(FtlcTy::I64, 0);
                fx.emit_store(FtlcTy::I64, slot_ptr, z, 8);
            }
            Val::Pair(_, _, _, _) => {
                let z = fx.emit_const(FtlcTy::I64, 0);
                fx.emit_store(FtlcTy::I64, slot_ptr, z, 8);
                fx.store_val_to_ptr(slot_ptr, val_layout, val);
            }
        }
    } else {
        // XMM / VReg (16-byte slot). Zero both halves first for narrow scalar loads.
        let z = fx.emit_const(FtlcTy::I64, 0);
        fx.emit_store(FtlcTy::I64, slot_ptr, z, 8);
        fx.emit_store(FtlcTy::I64, fx.emit_ptr_add(slot_ptr, 8), z, 8);
        match val {
            Val::Scalar(inst, fty) => {
                fx.emit_store(fty, slot_ptr, inst, fty_align(fty));
            }
            Val::ByRef(p) => {
                let sz = layout.size.bytes().min(16) as i64;
                if sz > 0 {
                    fx.emit_memcopy(slot_ptr, p, sz, 1);
                }
            }
            Val::Zst => {}
            Val::Pair(_, _, _, _) => {
                fx.store_val_to_ptr(slot_ptr, val_layout, val);
            }
        }
    }
}

fn load_operand_output<'tcx>(
    fx: &mut FnCx<'_, 'tcx>,
    ctx: *mut FtlcInst,
    slot: usize,
    place: Place<'tcx>,
    reg: PhysReg,
) {
    let off = (slot * 16) as i64;
    let slot_ptr = fx.emit_ptr_add(ctx, off);
    let dst = fx.lower_place(place);
    if reg.is_gpr() {
        if let Some(dst_ty) = abi::layout_scalar_ty(dst.layout) {
            let v64 = fx.emit_load(FtlcTy::I64, FtlcTy::I64, false, slot_ptr, 8);
            let out_v = match dst_ty {
                FtlcTy::F32 => {
                    let i32v = fx.coerce_int(v64, FtlcTy::I64, FtlcTy::I32, false);
                    unsafe {
                        (fx.api.emit_unop)(
                            fx.ftlc_fn,
                            fx.cur_bb,
                            ftlc_sys::UnOp::Bitcast as u8,
                            FtlcTy::F32 as u8,
                            i32v,
                        )
                    }
                }
                FtlcTy::F64 => unsafe {
                    (fx.api.emit_unop)(
                        fx.ftlc_fn,
                        fx.cur_bb,
                        ftlc_sys::UnOp::Bitcast as u8,
                        FtlcTy::F64 as u8,
                        v64,
                    )
                },
                _ => fx.coerce_int(v64, FtlcTy::I64, dst_ty, false),
            };
            fx.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(out_v, dst_ty));
        } else {
            let sz = dst.layout.size.bytes().min(8) as i64;
            if sz > 0 {
                fx.emit_memcopy(dst.ptr, slot_ptr, sz, 1);
            }
        }
    } else if let Some(dst_ty) = abi::layout_scalar_ty(dst.layout) {
        let v = fx.emit_load(dst_ty, dst_ty, false, slot_ptr, fty_align(dst_ty));
        fx.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(v, dst_ty));
    } else {
        let sz = dst.layout.size.bytes().min(16) as i64;
        if sz > 0 {
            fx.emit_memcopy(dst.ptr, slot_ptr, sz, 1);
        }
    }
}

fn fty_align(fty: FtlcTy) -> u32 {
    match fty {
        FtlcTy::I8 => 1,
        FtlcTy::I16 => 2,
        FtlcTy::I32 | FtlcTy::F32 => 4,
        _ => 8,
    }
}

fn render_template<'tcx>(
    template: &[InlineAsmTemplatePiece],
    ops: &[OpKind<'tcx>],
    assigned: &[Option<PhysReg>],
    is_aarch64: bool,
    att_syntax: bool,
) -> String {
    let mut out = String::new();
    for piece in template {
        match piece {
            InlineAsmTemplatePiece::String(s) => out.push_str(s),
            InlineAsmTemplatePiece::Placeholder { operand_idx, modifier, .. } => {
                let idx = *operand_idx;
                match &ops[idx] {
                    OpKind::Const(lit) => out.push_str(lit),
                    OpKind::Sym(sym) => out.push_str(sym),
                    _ => {
                        let reg = assigned[idx].expect("missing assigned register for InlineAsm operand");
                        let bsz = operand_byte_size(&ops[idx]);
                        let name = if is_aarch64 {
                            a64_reg_name(reg, *modifier, bsz)
                        } else {
                            x64_reg_name(reg, *modifier, bsz, att_syntax)
                        };
                        out.push_str(&name);
                    }
                }
            }
        }
    }
    out
}

fn emit_x64_thunk<'tcx>(
    sym: &str,
    ops: &[OpKind<'tcx>],
    assigned: &[Option<PhysReg>],
    rendered_body: &str,
    options: InlineAsmOptions,
) -> String {
    let mut asm = String::new();
    let att_syntax = options.contains(InlineAsmOptions::ATT_SYNTAX);
    let noreturn = options.contains(InlineAsmOptions::NORETURN);

    // Collect callee-saved GPRs touched by any operand (including scratch).
    let mut saved_callee: Vec<u8> = Vec::new();
    let mut seen_callee: HashSet<u8> = HashSet::new();
    for r in assigned.iter().flatten() {
        if r.is_x64_callee_saved() {
            if let PhysReg::X64Gpr(idx) = *r {
                if seen_callee.insert(idx) {
                    saved_callee.push(idx);
                }
            }
        }
    }

    asm.push_str(&format!(".globl {sym}\n.hidden {sym}\n.type {sym}, @function\n{sym}:\n"));
    for &idx in &saved_callee {
        asm.push_str(&format!("    pushq %{}\n", X64_GPR64[idx as usize]));
    }
    asm.push_str("    pushq %rdi\n");
    let pushes = saved_callee.len() + 1;
    // Entry rsp % 16 == 8; need rsp % 16 == 0 before user template.
    let need_pad = pushes % 2 == 0;
    if need_pad {
        asm.push_str("    subq $8, %rsp\n");
    }
    let ctx_rsp_off = if need_pad { 8 } else { 0 };

    // Load all In / InOut operands from (%rdi). Load any operand assigned to rdi LAST.
    let mut deferred_rdi: Option<(usize, PhysReg)> = None;
    for (i, op) in ops.iter().enumerate() {
        let Some(slot) = (match op {
            OpKind::In { slot, .. } | OpKind::InOut { slot, .. } => Some(*slot),
            OpKind::Out { .. } | OpKind::Const(_) | OpKind::Sym(_) => None,
        }) else {
            continue;
        };
        let reg = assigned[i].unwrap();
        if reg == PhysReg::X64Gpr(X64_RDI) {
            deferred_rdi = Some((slot, reg));
            continue;
        }
        emit_x64_load(&mut asm, slot, reg);
    }
    if let Some((slot, reg)) = deferred_rdi {
        emit_x64_load(&mut asm, slot, reg);
    }

    // User template.
    if !att_syntax {
        asm.push_str(".intel_syntax noprefix\n");
    }
    asm.push_str(rendered_body);
    if !rendered_body.ends_with('\n') {
        asm.push('\n');
    }
    if !att_syntax {
        asm.push_str(".att_syntax prefix\n");
    }

    if noreturn {
        asm.push_str("    ud2\n");
    } else {
        let mut outs: Vec<(usize, PhysReg)> = Vec::new();
        let mut live_out_gprs: HashSet<u8> = HashSet::new();
        for (i, op) in ops.iter().enumerate() {
            let slot_opt = match op {
                OpKind::Out { place: Some(_), slot: Some(s), .. } => Some(*s),
                OpKind::InOut { out_place: Some(_), slot, .. } => Some(*slot),
                _ => None,
            };
            if let Some(slot) = slot_opt {
                let reg = assigned[i].unwrap();
                outs.push((slot, reg));
                if let PhysReg::X64Gpr(g) = reg {
                    live_out_gprs.insert(g);
                }
            }
        }
        if !outs.is_empty() {
            let candidates = [
                X64_R11, X64_R10, X64_R9, X64_R8, X64_RDI, X64_RSI, X64_RDX, X64_RCX,
                X64_RAX, X64_RBX, X64_R12, X64_R13, X64_R14, X64_R15, X64_RBP,
            ];
            if let Some(&tmp_ctx) = candidates.iter().find(|g| !live_out_gprs.contains(g)) {
                let tmp_name = X64_GPR64[tmp_ctx as usize];
                asm.push_str(&format!("    movq {ctx_rsp_off}(%rsp), %{tmp_name}\n"));
                for &(slot, reg) in &outs {
                    emit_x64_store(&mut asm, slot, reg, tmp_name);
                }
            } else {
                // All 15 GPRs are outputs: swap r11 with saved ctx on stack, store all
                // non-r11 outputs via %r11, then recover original r11 via %rax.
                asm.push_str(&format!("    xchgq {ctx_rsp_off}(%rsp), %r11\n"));
                let mut r11_slot = 0usize;
                for &(slot, reg) in &outs {
                    if reg == PhysReg::X64Gpr(X64_R11) {
                        r11_slot = slot;
                    } else {
                        emit_x64_store(&mut asm, slot, reg, "r11");
                    }
                }
                asm.push_str(&format!(
                    "    movq {ctx_rsp_off}(%rsp), %rax\n    movq %rax, {}(%r11)\n",
                    r11_slot * 16
                ));
            }
        }
        if need_pad {
            asm.push_str("    addq $8, %rsp\n");
        }
        asm.push_str("    addq $8, %rsp\n");
        for &idx in saved_callee.iter().rev() {
            asm.push_str(&format!("    popq %{}\n", X64_GPR64[idx as usize]));
        }
        asm.push_str("    ret\n");
    }
    asm.push_str(&format!(".size {sym}, .-{sym}\n"));
    asm
}

fn emit_x64_load(asm: &mut String, slot: usize, reg: PhysReg) {
    let off = slot * 16;
    match reg {
        PhysReg::X64Gpr(g) => asm.push_str(&format!("    movq {off}(%rdi), %{}\n", X64_GPR64[g as usize])),
        PhysReg::X64Xmm(x) => asm.push_str(&format!("    movdqu {off}(%rdi), %xmm{x}\n")),
        _ => unreachable!(),
    }
}

fn emit_x64_store(asm: &mut String, slot: usize, reg: PhysReg, base: &str) {
    let off = slot * 16;
    match reg {
        PhysReg::X64Gpr(g) => asm.push_str(&format!("    movq %{}, {off}(%{base})\n", X64_GPR64[g as usize])),
        PhysReg::X64Xmm(x) => asm.push_str(&format!("    movdqu %xmm{x}, {off}(%{base})\n")),
        _ => unreachable!(),
    }
}

fn emit_a64_thunk<'tcx>(
    sym: &str,
    ops: &[OpKind<'tcx>],
    assigned: &[Option<PhysReg>],
    rendered_body: &str,
    options: InlineAsmOptions,
    is_macos: bool,
) -> String {
    let mut asm = String::new();
    let noreturn = options.contains(InlineAsmOptions::NORETURN);
    let msym = if is_macos {
        format!("_{sym}")
    } else {
        sym.to_string()
    };

    let mut saved_gprs: Vec<u8> = Vec::new();
    let mut seen_gprs: HashSet<u8> = HashSet::new();
    let mut saved_vecs: Vec<u8> = Vec::new();
    let mut seen_vecs: HashSet<u8> = HashSet::new();
    for r in assigned.iter().flatten() {
        if r.is_a64_callee_saved_gpr() {
            if let PhysReg::A64Gpr(g) = *r {
                if seen_gprs.insert(g) {
                    saved_gprs.push(g);
                }
            }
        } else if r.is_a64_callee_saved_vec() {
            if let PhysReg::A64Vec(v) = *r {
                if seen_vecs.insert(v) {
                    saved_vecs.push(v);
                }
            }
        }
    }

    if is_macos {
        asm.push_str(&format!(".globl {msym}\n.private_extern {msym}\n.p2align 2\n{msym}:\n"));
    } else {
        asm.push_str(&format!(".globl {msym}\n.hidden {msym}\n.type {msym}, @function\n.p2align 2\n{msym}:\n"));
    }

    // Save callee-saved GPRs and FP regs (8-byte d8..d15 lower halves per AAPCS64), keeping sp 16B aligned.
    let mut gpr_pairs = saved_gprs.chunks(2);
    while let Some(chunk) = gpr_pairs.next() {
        if chunk.len() == 2 {
            asm.push_str(&format!("    stp x{}, x{}, [sp, #-16]!\n", chunk[0], chunk[1]));
        } else {
            asm.push_str(&format!("    str x{}, [sp, #-16]!\n", chunk[0]));
        }
    }
    let mut vec_pairs = saved_vecs.chunks(2);
    while let Some(chunk) = vec_pairs.next() {
        if chunk.len() == 2 {
            asm.push_str(&format!("    stp d{}, d{}, [sp, #-16]!\n", chunk[0], chunk[1]));
        } else {
            asm.push_str(&format!("    str d{}, [sp, #-16]!\n", chunk[0]));
        }
    }
    // Save ctx (x0) at [sp].
    asm.push_str("    str x0, [sp, #-16]!\n");

    // Load all In / InOut operands from [x0, #off]. Load x0 LAST.
    let mut deferred_x0: Option<(usize, PhysReg)> = None;
    for (i, op) in ops.iter().enumerate() {
        let Some(slot) = (match op {
            OpKind::In { slot, .. } | OpKind::InOut { slot, .. } => Some(*slot),
            OpKind::Out { .. } | OpKind::Const(_) | OpKind::Sym(_) => None,
        }) else {
            continue;
        };
        let reg = assigned[i].unwrap();
        if reg == PhysReg::A64Gpr(0) {
            deferred_x0 = Some((slot, reg));
            continue;
        }
        emit_a64_load(&mut asm, slot, reg);
    }
    if let Some((slot, reg)) = deferred_x0 {
        emit_a64_load(&mut asm, slot, reg);
    }

    asm.push_str(rendered_body);
    if !rendered_body.ends_with('\n') {
        asm.push('\n');
    }

    if noreturn {
        asm.push_str("    brk #1\n");
    } else {
        let mut outs: Vec<(usize, PhysReg)> = Vec::new();
        let mut live_out_gprs: HashSet<u8> = HashSet::new();
        for (i, op) in ops.iter().enumerate() {
            let slot_opt = match op {
                OpKind::Out { place: Some(_), slot: Some(s), .. } => Some(*s),
                OpKind::InOut { out_place: Some(_), slot, .. } => Some(*slot),
                _ => None,
            };
            if let Some(slot) = slot_opt {
                let reg = assigned[i].unwrap();
                outs.push((slot, reg));
                if let PhysReg::A64Gpr(g) = reg {
                    live_out_gprs.insert(g);
                }
            }
        }
        if !outs.is_empty() {
            let candidates: Vec<u8> = [16u8, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0]
                .into_iter()
                .chain(19u8..=28)
                .collect();
            if let Some(&tmp_ctx) = candidates.iter().find(|g| !live_out_gprs.contains(g)) {
                asm.push_str(&format!("    ldr x{tmp_ctx}, [sp]\n"));
                for &(slot, reg) in &outs {
                    emit_a64_store(&mut asm, slot, reg, tmp_ctx);
                }
            } else {
                // All 27 GPRs are outputs: spill x16, load ctx into x16, store all others, then store saved x16 via x17.
                asm.push_str("    str x16, [sp, #-16]!\n    ldr x16, [sp, #16]\n");
                let mut x16_slot = 0usize;
                for &(slot, reg) in &outs {
                    if reg == PhysReg::A64Gpr(16) {
                        x16_slot = slot;
                    } else {
                        emit_a64_store(&mut asm, slot, reg, 16);
                    }
                }
                asm.push_str(&format!(
                    "    ldr x17, [sp], #16\n    str x17, [x16, #{}]\n",
                    x16_slot * 16
                ));
            }
        }
        asm.push_str("    add sp, sp, #16\n");
        for chunk in saved_vecs.chunks(2).rev() {
            if chunk.len() == 2 {
                asm.push_str(&format!("    ldp d{}, d{}, [sp], #16\n", chunk[0], chunk[1]));
            } else {
                asm.push_str(&format!("    ldr d{}, [sp], #16\n", chunk[0]));
            }
        }
        for chunk in saved_gprs.chunks(2).rev() {
            if chunk.len() == 2 {
                asm.push_str(&format!("    ldp x{}, x{}, [sp], #16\n", chunk[0], chunk[1]));
            } else {
                asm.push_str(&format!("    ldr x{}, [sp], #16\n", chunk[0]));
            }
        }
        asm.push_str("    ret\n");
    }
    if !is_macos {
        asm.push_str(&format!(".size {msym}, .-{msym}\n"));
    }
    asm
}

fn emit_a64_load(asm: &mut String, slot: usize, reg: PhysReg) {
    let off = slot * 16;
    match reg {
        PhysReg::A64Gpr(g) => asm.push_str(&format!("    ldr x{g}, [x0, #{off}]\n")),
        PhysReg::A64Vec(v) => asm.push_str(&format!("    ldr q{v}, [x0, #{off}]\n")),
        _ => unreachable!(),
    }
}

fn emit_a64_store(asm: &mut String, slot: usize, reg: PhysReg, base: u8) {
    let off = slot * 16;
    match reg {
        PhysReg::A64Gpr(g) => asm.push_str(&format!("    str x{g}, [x{base}, #{off}]\n")),
        PhysReg::A64Vec(v) => asm.push_str(&format!("    str q{v}, [x{base}, #{off}]\n")),
        _ => unreachable!(),
    }
}

fn operand_layout<'tcx>(fx: &FnCx<'_, 'tcx>, ty: Ty<'tcx>) -> TyAndLayout<'tcx> {
    fx.cx.layout_of(fx.monomorphize(ty))
}

pub(crate) fn lower_inline_asm_thunk<'tcx>(
    fx: &mut FnCx<'_, 'tcx>,
    template: &[InlineAsmTemplatePiece],
    operands: &[InlineAsmOperand<'tcx>],
    options: InlineAsmOptions,
) {
    let is_aarch64 = fx.cx.is_aarch64;
    let is_macos = fx.cx.is_macos;
    let att_syntax = !is_aarch64 && options.contains(InlineAsmOptions::ATT_SYNTAX);

    let mut ops: Vec<OpKind<'tcx>> = Vec::with_capacity(operands.len());
    let mut num_slots: usize = 0;

    for op in operands {
        match op {
            InlineAsmOperand::In { reg, value } => {
                let l = operand_layout(fx, value.ty(fx.mir, fx.cx.tcx));
                let slot = num_slots;
                num_slots += 1;
                ops.push(OpKind::In {
                    reg_spec: *reg,
                    value: value.clone(),
                    byte_size: l.size.bytes(),
                    slot,
                    layout: l,
                });
            }
            InlineAsmOperand::Out { reg, late, place } => {
                let (slot, bsz) = if let Some(p) = place {
                    let l = operand_layout(fx, p.ty(fx.mir, fx.cx.tcx).ty);
                    let s = num_slots;
                    num_slots += 1;
                    (Some(s), l.size.bytes())
                } else {
                    (None, 8)
                };
                ops.push(OpKind::Out {
                    reg_spec: *reg,
                    late: *late,
                    place: *place,
                    byte_size: bsz,
                    slot,
                });
            }
            InlineAsmOperand::InOut { reg, late: _, in_value, out_place } => {
                let in_l = operand_layout(fx, in_value.ty(fx.mir, fx.cx.tcx));
                let out_l = out_place.map(|p| operand_layout(fx, p.ty(fx.mir, fx.cx.tcx).ty));
                let bsz = out_l.map(|l| l.size.bytes()).unwrap_or_else(|| in_l.size.bytes());
                let slot = num_slots;
                num_slots += 1;
                ops.push(OpKind::InOut {
                    reg_spec: *reg,
                    in_value: in_value.clone(),
                    out_place: *out_place,
                    byte_size: bsz,
                    slot,
                    in_layout: in_l,
                });
            }
            InlineAsmOperand::Const { value } => {
                ops.push(OpKind::Const(format_const_literal(fx, value)));
            }
            InlineAsmOperand::SymFn { value } => {
                let c = fx.monomorphize(value.const_);
                let ty = fx.monomorphize(c.ty());
                let rustc_middle::ty::TyKind::FnDef(def_id, args) = ty.kind() else {
                    panic!("expected FnDef in InlineAsmOperand::SymFn, got `{ty}`");
                };
                let args = args.skip_binder();
                let inst = Instance::expect_resolve(
                    fx.cx.tcx,
                    fx.cx.typing_env(),
                    def_id,
                    args,
                    rustc_span::DUMMY_SP,
                );
                let raw_sym = fx.cx.tcx.symbol_name(inst).name.to_string();
                ops.push(OpKind::Sym(sym_mangled_name(fx, &raw_sym)));
            }
            InlineAsmOperand::SymStatic { def_id } => {
                let inst = Instance::mono(fx.cx.tcx, *def_id);
                let raw_sym = fx.cx.tcx.symbol_name(inst).name.to_string();
                ops.push(OpKind::Sym(sym_mangled_name(fx, &raw_sym)));
            }
            InlineAsmOperand::Label { .. } => {
                panic!("unsupported InlineAsmOperand::Label (asm_goto) in FTLC backend");
            }
        }
    }

    let assigned = allocate_registers(&ops, is_aarch64);
    let rendered_body = render_template(template, &ops, &assigned, is_aarch64, att_syntax);

    let thunk_idx = fx.cx.asm_thunks.len();
    let sym = format!("__ftlc_asm_{}_{thunk_idx}", fx.cx.asm_cgu_tag);
    let thunk_asm = if is_aarch64 {
        emit_a64_thunk(&sym, &ops, &assigned, &rendered_body, options, is_macos)
    } else {
        emit_x64_thunk(&sym, &ops, &assigned, &rendered_body, options)
    };
    fx.cx.asm_thunks.push(thunk_asm);

    // Caller bridge: allocate 16B-aligned ctx buffer, store inputs, call thunk, load outputs.
    let ctx_bytes = (num_slots.max(1) * 16) as i64;
    let ctx = unsafe { (fx.api.emit_entry_alloca)(fx.ftlc_fn, ctx_bytes, 16) };

    for (i, op) in ops.iter().enumerate() {
        match op {
            OpKind::In { value, slot, layout, .. } => {
                store_operand_input(fx, ctx, *slot, value, *layout, assigned[i].unwrap());
            }
            OpKind::InOut { in_value, slot, in_layout, .. } => {
                store_operand_input(fx, ctx, *slot, in_value, *in_layout, assigned[i].unwrap());
            }
            _ => {}
        }
    }

    let thunk_fn = fx
        .cx
        .ftlc
        .add_func_extern(&sym, FtlcTy::None, &[FtlcTy::I64], false);
    unsafe {
        (fx.api.emit_call)(
            fx.ftlc_fn,
            fx.cur_bb,
            thunk_fn,
            FtlcTy::None as u8,
            [ctx].as_ptr(),
            1,
        );
    }

    if !options.contains(InlineAsmOptions::NORETURN) {
        for (i, op) in ops.iter().enumerate() {
            match op {
                OpKind::Out { place: Some(p), slot: Some(slot), .. }
                | OpKind::InOut { out_place: Some(p), slot, .. } => {
                    load_operand_output(fx, ctx, *slot, *p, assigned[i].unwrap());
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn assemble_asm_thunks(
    sess: &Session,
    thunks: &[String],
    obj_path: &Path,
) -> Option<PathBuf> {
    if thunks.is_empty() {
        return None;
    }
    let is_macos = matches!(sess.target.os, rustc_target::spec::Os::MacOs);
    let is_aarch64 = matches!(sess.target.arch, Arch::AArch64);
    let mut source = String::new();
    if is_aarch64 && !is_macos {
        // Allow runtime-feature-gated ARMv8.x instructions (e.g., dit, sb, crypto) in GNU as.
        source.push_str(".arch armv8.5-a+crypto\n");
    }
    source.push_str(".text\n");
    for t in thunks {
        source.push_str(t);
        source.push('\n');
    }
    if !is_macos {
        source.push_str(".section .note.GNU-stack,\"\",@progbits\n");
    }

    let asm_obj_path = obj_path.with_extension("ftlc_asm.o");
    let mut cmd = Command::new("cc");
    cmd.arg("-c").arg("-x").arg("assembler");
    if is_macos && is_aarch64 {
        cmd.arg("-arch").arg("arm64");
    }
    cmd.arg("-o").arg(&asm_obj_path).arg("-");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn `cc` to assemble FTLC inline-asm thunks: {e}"));
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(source.as_bytes())
            .unwrap_or_else(|e| panic!("failed to write FTLC inline-asm thunks to `cc`: {e}"));
    }
    let output = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("failed waiting on `cc` for FTLC inline-asm thunks: {e}"));
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "FTLC inline-asm thunk assembly failed ({}):\n{stderr}\n--- assembly ---\n{source}",
            output.status
        );
    }
    Some(asm_obj_path)
}
