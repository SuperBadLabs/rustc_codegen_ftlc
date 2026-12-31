use crate::mir_lower::FnCx;
use ftlc_sys::{BinOp, FtlcInst, Ty as FtlcTy};
use rustc_abi::BackendRepr;
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, BinOp as MirBinOp, Const, ConstValue, Local, Operand, Place,
    PlaceElem, Rvalue, StatementKind, TerminatorKind, UnOp as MirUnOp,
};
use rustc_middle::ty;
use std::collections::HashMap;

const VOP_MAP_SHIFT: i64 = 8;
const VOP_PREFIX_SHIFT: i64 = 10;
const VOP_HAS_IMM: i64 = 1 << 12;
const VOP_UNARY: i64 = 1 << 14;
const VOP_L256: i64 = 1 << 15;
const VOP_IMM_SHIFT: i64 = 16;
const VOP_W: i64 = 1 << 28;
const VOP_D256: i64 = 1 << 29;
const VOP_X256: i64 = 1 << 30;
const VOP_Y256: i64 = 1 << 31;
const VOP_VEX: i64 = 1 << 33;
const VOP_IS4: i64 = 1 << 34;
const VOP_EVEX: i64 = 1 << 37;
const VOP_NEON: i64 = VOP_EVEX | VOP_IS4;
const YMM3: i64 = VOP_L256 | VOP_D256 | VOP_X256 | VOP_Y256;

#[inline]
const fn neon_misc_unary(q: bool, u: bool, size: i64, mopc: i64) -> i64 {
    VOP_NEON
        | (3 << VOP_MAP_SHIFT)
        | (if u { 1 } else { 0 } << 7)
        | (size << 5)
        | 24
        | (((if q { 1 } else { 0 } << 5) | mopc) << VOP_IMM_SHIFT)
}
// Matches Ftl::IR::VToIntKind in ftlc/src/ir/ir.h
const VTOINT_MOVEMASK_B: i64 = 0;
const VTOINT_LOW64: i64 = 3;
const VTOINT_LOW32: i64 = 4;

#[derive(Clone, Debug)]
struct LaneSrc<'tcx> {
    root: Place<'tcx>,
    index: u64,
}

#[derive(Clone, Debug)]
enum ElemOp<'tcx> {
    Copy(LaneSrc<'tcx>),
    BinVV {
        op: MirBinOp,
        a: LaneSrc<'tcx>,
        b: LaneSrc<'tcx>,
    },
    BinVS {
        op: MirBinOp,
        a: LaneSrc<'tcx>,
        scalar: Operand<'tcx>,
    },
    BinSV {
        op: MirBinOp,
        scalar: Operand<'tcx>,
        b: LaneSrc<'tcx>,
    },
    Un {
        op: MirUnOp,
        a: LaneSrc<'tcx>,
    },
    Cast {
        kind: mir::CastKind,
        a: LaneSrc<'tcx>,
        src_elem_ty: ty::Ty<'tcx>,
    },
}

fn vec_ty_for_bytes(bytes: u64, has_avx2: bool) -> Option<FtlcTy> {
    match bytes {
        16 => Some(FtlcTy::V128),
        32 if has_avx2 => Some(FtlcTy::V256),
        _ => None,
    }
}

fn lane_scalar_ty<'tcx>(ty: ty::Ty<'tcx>) -> Option<(FtlcTy, u64, bool)> {
    match ty.kind() {
        ty::Uint(u) => match u.bit_width() {
            Some(8) => Some((FtlcTy::I8, 1, false)),
            Some(16) => Some((FtlcTy::I16, 2, false)),
            Some(32) => Some((FtlcTy::I32, 4, false)),
            Some(64) => Some((FtlcTy::I64, 8, false)),
            _ => None,
        },
        ty::Int(i) => match i.bit_width() {
            Some(8) => Some((FtlcTy::I8, 1, true)),
            Some(16) => Some((FtlcTy::I16, 2, true)),
            Some(32) => Some((FtlcTy::I32, 4, true)),
            Some(64) => Some((FtlcTy::I64, 8, true)),
            _ => None,
        },
        ty::Float(f) => match f {
            ty::FloatTy::F32 => Some((FtlcTy::F32, 4, false)),
            ty::FloatTy::F64 => Some((FtlcTy::F64, 8, false)),
            _ => None,
        },
        _ => None,
    }
}

fn same_base_place<'tcx>(a: &Place<'tcx>, b: &Place<'tcx>) -> bool {
    a.local == b.local && a.projection == b.projection
}

fn strip_last_proj<'tcx>(tcx: ty::TyCtxt<'tcx>, p: &Place<'tcx>) -> Option<(Place<'tcx>, u64)> {
    let last = p.projection.last()?;
    if let PlaceElem::ConstantIndex { offset, from_end: false, .. } = last {
        let root = Place {
            local: p.local,
            projection: tcx.mk_place_elems(&p.projection[..p.projection.len() - 1]),
        };
        Some((root, *offset))
    } else {
        None
    }
}

fn same_const_operand<'tcx>(a: &Operand<'tcx>, b: &Operand<'tcx>) -> bool {
    match (a, b) {
        (Operand::Copy(pa), Operand::Copy(pb))
        | (Operand::Move(pa), Operand::Move(pb))
        | (Operand::Copy(pa), Operand::Move(pb))
        | (Operand::Move(pa), Operand::Copy(pb)) => same_base_place(pa, pb),
        (Operand::Constant(ca), Operand::Constant(cb)) => match (ca.const_, cb.const_) {
            (Const::Val(ConstValue::Scalar(sa), ta), Const::Val(ConstValue::Scalar(sb), tb)) => {
                ta == tb && sa == sb
            }
            _ => false,
        },
        _ => false,
    }
}

fn supported_vec_binop(op: MirBinOp, lane_ty: FtlcTy, signed: bool, is_vv: bool, has_avx2: bool, is_aarch64: bool) -> bool {
    let is_fp = matches!(lane_ty, FtlcTy::F32 | FtlcTy::F64);
    if is_fp {
        return matches!(op, MirBinOp::Add | MirBinOp::Sub | MirBinOp::Mul | MirBinOp::Div);
    }
    match op {
        MirBinOp::Add | MirBinOp::Sub | MirBinOp::BitAnd | MirBinOp::BitOr | MirBinOp::BitXor => true,
        MirBinOp::Mul => {
            match lane_ty {
                FtlcTy::I16 => true,
                FtlcTy::I32 => has_avx2 || is_aarch64,
                _ => false,
            }
        }
        MirBinOp::Shl | MirBinOp::Shr => {
            if is_vv {
                return false;
            }
            if op == MirBinOp::Shr && lane_ty == FtlcTy::I64 && signed {
                return false;
            }
            matches!(lane_ty, FtlcTy::I16 | FtlcTy::I32 | FtlcTy::I64)
        }
        _ => false,
    }
}

impl<'a, 'tcx> FnCx<'a, 'tcx> {
    /// Emit a native V128/V256 splat vector from a scalar instruction.
    /// For I8/I16 (where FTLC's Op::Splat uses 32-bit pshufd/vpbroadcastd), replicates the
    /// narrow lane across a 32-bit word first so SSE2 and AVX2 both stay exact.
    pub(crate) fn emit_scalar_splat_vec(&self, vty: FtlcTy, lane_ty: FtlcTy, scalar: *mut FtlcInst) -> *mut FtlcInst {
        match lane_ty {
            FtlcTy::F32 | FtlcTy::F64 | FtlcTy::I32 | FtlcTy::I64 => unsafe {
                (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, lane_ty as u8, 0, scalar)
            },
            FtlcTy::I16 => {
                let s32 = self.coerce_int(scalar, FtlcTy::I16, FtlcTy::I32, false);
                let lo = self.emit_binop(BinOp::And, FtlcTy::I32, s32, self.emit_const(FtlcTy::I32, 0xFFFF));
                let rep = self.emit_binop(BinOp::Mul, FtlcTy::I32, lo, self.emit_const(FtlcTy::I32, 0x0001_0001));
                unsafe { (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, rep) }
            }
            FtlcTy::I8 => {
                let s32 = self.coerce_int(scalar, FtlcTy::I8, FtlcTy::I32, false);
                let lo = self.emit_binop(BinOp::And, FtlcTy::I32, s32, self.emit_const(FtlcTy::I32, 0xFF));
                let rep = self.emit_binop(BinOp::Mul, FtlcTy::I32, lo, self.emit_const(FtlcTy::I32, 0x0101_0101));
                unsafe { (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, rep) }
            }
            _ => unreachable!("unsupported splat lane ty {lane_ty:?}"),
        }
    }

    pub(crate) fn try_emit_array_splat_val(
        &mut self,
        dst_ptr: *mut FtlcInst,
        dst_align: u32,
        elem_ty: ty::Ty<'tcx>,
        n: u64,
        val_op: &Operand<'tcx>,
    ) -> bool {
        let Some((lane_ty, elem_sz, _)) = lane_scalar_ty(elem_ty) else { return false; };
        if n < 2 {
            return false;
        }
        let total_bytes = n * elem_sz;
        let dual_128 = self.cx.is_aarch64 && total_bytes == 32;
        let vty = if dual_128 {
            FtlcTy::V128
        } else {
            let Some(v) = vec_ty_for_bytes(total_bytes, self.cx.has_avx2) else { return false; };
            v
        };
        let (v, l) = self.lower_operand(val_op);
        let (s, st) = self.val_as_scalar(v, l);
        let s_coerced = if matches!(lane_ty, FtlcTy::F32 | FtlcTy::F64) {
            s
        } else {
            self.coerce_int(s, st, lane_ty, false)
        };
        let vec = self.emit_scalar_splat_vec(vty, lane_ty, s_coerced);
        if dual_128 {
            let al = dst_align.min(16).max(1);
            self.emit_store(FtlcTy::V128, dst_ptr, vec, al);
            self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), vec, al);
        } else {
            self.emit_store(vty, dst_ptr, vec, dst_align.max(1));
        }
        true
    }

    fn emit_vec_binop_general(
        &self,
        op: MirBinOp,
        vty: FtlcTy,
        lane_ty: FtlcTy,
        signed: bool,
        a: *mut FtlcInst,
        b: *mut FtlcInst,
    ) -> *mut FtlcInst {
        let is_fp = matches!(lane_ty, FtlcTy::F32 | FtlcTy::F64);
        let is_256 = vty == FtlcTy::V256;
        if op == MirBinOp::Mul && !is_fp {
            let ymm3 = if is_256 { YMM3 } else { 0 };
            let enc = match lane_ty {
                FtlcTy::I16 => 0xD5i64 | ymm3,               // pmullw / vpmullw
                FtlcTy::I32 => 0x40i64 | (1 << 8) | ymm3,    // pmulld / vpmulld
                _ => unreachable!(),
            };
            let ops = [a, b];
            return unsafe {
                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, lane_ty as u8, enc, ops.as_ptr(), 2)
            };
        }
        let bop = match (op, is_fp, signed) {
            (MirBinOp::Add, true, _) => BinOp::FAdd,
            (MirBinOp::Sub, true, _) => BinOp::FSub,
            (MirBinOp::Mul, true, _) => BinOp::FMul,
            (MirBinOp::Div, true, _) => BinOp::FDiv,
            (MirBinOp::Add, false, _) => BinOp::Add,
            (MirBinOp::Sub, false, _) => BinOp::Sub,
            (MirBinOp::BitAnd, false, _) => BinOp::And,
            (MirBinOp::BitOr, false, _) => BinOp::Or,
            (MirBinOp::BitXor, false, _) => BinOp::Xor,
            (MirBinOp::Shl, false, _) => BinOp::Shl,
            (MirBinOp::Shr, false, false) => BinOp::Shr,
            (MirBinOp::Shr, false, true) => BinOp::Sar,
            _ => unreachable!("unsupported vec binop {op:?} on {lane_ty:?}"),
        };
        unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, lane_ty as u8, a, b) }
    }

    /// Try to lower `AggregateKind::Array(elem_ty)` of 16B or 32B (AVX2) directly into native
    /// `V128`/`V256` instructions (`splat`, contiguous vector copy, elementwise `+ - * & | ^ << >> ! -`).
    /// Runs at MIR lowering time (before FTLC's `inline_calls(m)`), shrinking e.g. `u16x16::sub`
    /// from ~120 scalar IR ops down to 3 vector IR ops so FTLC inlines it into every hot loop.
    pub(crate) fn try_lower_array_aggregate_simd(
        &mut self,
        dst_ptr: *mut FtlcInst,
        dst_align: u32,
        elem_ty: ty::Ty<'tcx>,
        fields: &[Operand<'tcx>],
        bb_stmts: &[mir::Statement<'tcx>],
    ) -> bool {
        let n = fields.len() as u64;
        let elem_ty = self.monomorphize(elem_ty);
        let Some((lane_ty, elem_sz, signed)) = lane_scalar_ty(elem_ty) else { return false; };
        if n < 2 {
            return false;
        }
        let total_bytes = n * elem_sz;
        let dual_128 = self.cx.is_aarch64 && total_bytes == 32;
        let vty = if dual_128 {
            FtlcTy::V128
        } else {
            let Some(v) = vec_ty_for_bytes(total_bytes, self.cx.has_avx2) else { return false; };
            v
        };

        // 1. Uniform splat: `[x, x, ..., x]` (identical const or same Copy/Move place)
        let first = &fields[0];
        if fields.iter().all(|f| same_const_operand(first, f)) {
            let is_copyable = match first {
                Operand::Constant(c) => matches!(c.const_, Const::Val(ConstValue::Scalar(_), _)),
                Operand::Copy(_) | Operand::Move(_) => true,
                _ => false,
            };
            if is_copyable {
                return self.try_emit_array_splat_val(dst_ptr, dst_align, elem_ty, n, first);
            }
        }

        // 2. Build local -> (stmt_idx, last defining Rvalue) map within prior statements of this basic block
        let mut local_rhs: HashMap<Local, (usize, &Rvalue<'tcx>)> = HashMap::new();
        for (idx, s) in bb_stmts.iter().enumerate() {
            if let StatementKind::Assign(assign) = &s.kind {
                let (pl, rv) = assign.as_ref();
                if pl.projection.is_empty() {
                    local_rhs.insert(pl.local, (idx, rv));
                }
            }
        }

        // Follow single-local Use(Copy/Move) chains to underlying place or Rvalue
        let trace_lane_src = |op: &Operand<'tcx>, earliest: &mut Option<usize>| -> Option<LaneSrc<'tcx>> {
            let mut cur = op;
            for _ in 0..4 {
                match cur {
                    Operand::Copy(p) | Operand::Move(p) => {
                        if let Some((root, idx)) = strip_last_proj(self.cx.tcx, p) {
                            return Some(LaneSrc { root, index: idx });
                        }
                        if p.projection.is_empty() {
                            if let Some((def_idx, Rvalue::Use(inner, _))) = local_rhs.get(&p.local).copied() {
                                *earliest = Some(earliest.map_or(def_idx, |e| e.min(def_idx)));
                                cur = inner;
                                continue;
                            }
                        }
                        return None;
                    }
                    _ => return None,
                }
            }
            None
        };

        let trace_elem_op = |op: &Operand<'tcx>, earliest: &mut Option<usize>| -> Option<ElemOp<'tcx>> {
            let mut cur = op;
            for _ in 0..4 {
                match cur {
                    Operand::Copy(p) | Operand::Move(p) => {
                        if let Some((root, idx)) = strip_last_proj(self.cx.tcx, p) {
                            return Some(ElemOp::Copy(LaneSrc { root, index: idx }));
                        }
                        if p.projection.is_empty() {
                            if let Some((def_idx, rv)) = local_rhs.get(&p.local).copied() {
                                *earliest = Some(earliest.map_or(def_idx, |e| e.min(def_idx)));
                                match rv {
                                    Rvalue::Use(inner, _) => {
                                        cur = inner;
                                        continue;
                                    }
                                    Rvalue::BinaryOp(bop, ops) => {
                                        let la = trace_lane_src(&ops.0, earliest);
                                        let lb = trace_lane_src(&ops.1, earliest);
                                        match (la, lb) {
                                            (Some(a), Some(b)) => return Some(ElemOp::BinVV { op: *bop, a, b }),
                                            (Some(a), None) => return Some(ElemOp::BinVS { op: *bop, a, scalar: ops.1.clone() }),
                                            (None, Some(b)) => return Some(ElemOp::BinSV { op: *bop, scalar: ops.0.clone(), b }),
                                            _ => return None,
                                        }
                                    }
                                    Rvalue::UnaryOp(uop, inner) => {
                                        let a = trace_lane_src(inner, earliest)?;
                                        return Some(ElemOp::Un { op: *uop, a });
                                    }
                                    Rvalue::Cast(ckind, inner, _) => {
                                        let a = trace_lane_src(inner, earliest)?;
                                        let src_elem_ty = self.monomorphize(inner.ty(self.mir, self.cx.tcx));
                                        return Some(ElemOp::Cast { kind: *ckind, a, src_elem_ty });
                                    }
                                    _ => return None,
                                }
                            }
                        }
                        return None;
                    }
                    _ => return None,
                }
            }
            None
        };

        let has_clobber_after = |earliest: Option<usize>, roots: &[Local]| -> bool {
            let Some(start) = earliest else { return false; };
            for s in &bb_stmts[start..] {
                if let StatementKind::Assign(assign) = &s.kind {
                    let (pl, _) = assign.as_ref();
                    if pl.is_indirect() || roots.contains(&pl.local) {
                        return true;
                    }
                }
            }
            false
        };

        let mut earliest_def: Option<usize> = None;
        let Some(elem0) = trace_elem_op(first, &mut earliest_def) else { return false; };
        let expected_bytes = n * elem_sz;
        let load_vec = |fx: &mut Self, root: &Place<'tcx>| -> Option<*mut FtlcInst> {
            let pr = fx.lower_place(*root);
            if pr.layout.size.bytes() != expected_bytes {
                return None;
            }
            let align = pr.layout.align.bytes().max(1) as u32;
            Some(fx.emit_load(vty, vty, false, pr.ptr, align))
        };
        let load_vec_pair = |fx: &mut Self, root: &Place<'tcx>| -> Option<(*mut FtlcInst, *mut FtlcInst)> {
            let pr = fx.lower_place(*root);
            if pr.layout.size.bytes() != expected_bytes {
                return None;
            }
            let align = pr.layout.align.bytes().min(16).max(1) as u32;
            let v0 = fx.emit_load(FtlcTy::V128, FtlcTy::V128, false, pr.ptr, align);
            let v1 = fx.emit_load(FtlcTy::V128, FtlcTy::V128, false, fx.emit_ptr_add(pr.ptr, 16), align);
            Some((v0, v1))
        };

        match elem0 {
            ElemOp::Copy(ref s0) if s0.index == 0 => {
                for (k, fop) in fields.iter().enumerate() {
                    match trace_elem_op(fop, &mut earliest_def) {
                        Some(ElemOp::Copy(sk)) if sk.index == k as u64 && same_base_place(&sk.root, &s0.root) => {}
                        _ => return false,
                    }
                }
                if has_clobber_after(earliest_def, &[s0.root.local]) {
                    return false;
                }
                let s0_root = s0.root;
                if dual_128 {
                    let Some((v0, v1)) = load_vec_pair(self, &s0_root) else { return false; };
                    let al = dst_align.min(16).max(1);
                    self.emit_store(FtlcTy::V128, dst_ptr, v0, al);
                    self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), v1, al);
                } else {
                    let Some(va) = load_vec(self, &s0_root) else { return false; };
                    self.emit_store(vty, dst_ptr, va, dst_align.max(1));
                }
                true
            }
            ElemOp::BinVV { op, ref a, ref b } if a.index == 0 && b.index == 0 => {
                if !supported_vec_binop(op, lane_ty, signed, true, self.cx.has_avx2, self.cx.is_aarch64) {
                    return false;
                }
                for (k, fop) in fields.iter().enumerate() {
                    match trace_elem_op(fop, &mut earliest_def) {
                        Some(ElemOp::BinVV { op: ok, a: ak, b: bk })
                            if ok == op
                                && ak.index == k as u64
                                && bk.index == k as u64
                                && same_base_place(&ak.root, &a.root)
                                && same_base_place(&bk.root, &b.root) => {}
                        _ => return false,
                    }
                }
                if has_clobber_after(earliest_def, &[a.root.local, b.root.local]) {
                    return false;
                }
                let (a_root, b_root) = (a.root, b.root);
                if dual_128 {
                    let Some((a0, a1)) = load_vec_pair(self, &a_root) else { return false; };
                    let Some((b0, b1)) = load_vec_pair(self, &b_root) else { return false; };
                    let r0 = self.emit_vec_binop_general(op, FtlcTy::V128, lane_ty, signed, a0, b0);
                    let r1 = self.emit_vec_binop_general(op, FtlcTy::V128, lane_ty, signed, a1, b1);
                    let al = dst_align.min(16).max(1);
                    self.emit_store(FtlcTy::V128, dst_ptr, r0, al);
                    self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, al);
                } else {
                    let Some(va) = load_vec(self, &a_root) else { return false; };
                    let Some(vb) = load_vec(self, &b_root) else { return false; };
                    let res = self.emit_vec_binop_general(op, vty, lane_ty, signed, va, vb);
                    self.emit_store(vty, dst_ptr, res, dst_align.max(1));
                }
                true
            }
            ElemOp::BinVS { op, ref a, ref scalar } if a.index == 0 => {
                if !supported_vec_binop(op, lane_ty, signed, false, self.cx.has_avx2, self.cx.is_aarch64) {
                    return false;
                }
                for (k, fop) in fields.iter().enumerate() {
                    match trace_elem_op(fop, &mut earliest_def) {
                        Some(ElemOp::BinVS { op: ok, a: ak, scalar: sk })
                            if ok == op
                                && ak.index == k as u64
                                && same_base_place(&ak.root, &a.root)
                                && same_const_operand(&sk, scalar) => {}
                        _ => return false,
                    }
                }
                let mut roots = vec![a.root.local];
                if let Operand::Copy(sp) | Operand::Move(sp) = scalar {
                    roots.push(sp.local);
                }
                if has_clobber_after(earliest_def, &roots) {
                    return false;
                }
                let a_root = a.root;
                let scalar_op = scalar.clone();
                let is_shift = matches!(op, MirBinOp::Shl | MirBinOp::Shr);
                let vb = if is_shift {
                    let mask = match lane_ty {
                        FtlcTy::I16 => 15i64,
                        FtlcTy::I32 => 31i64,
                        FtlcTy::I64 => 63i64,
                        _ => 63i64,
                    };
                    if let Some(c) = self.cx.eval_const_int_operand(self.instance, &scalar_op) {
                        self.emit_const(FtlcTy::I32, (c as i64) & mask)
                    } else {
                        let (sv, sl) = self.lower_operand(&scalar_op);
                        let (si, st) = self.val_as_scalar(sv, sl);
                        let s32 = self.coerce_int(si, st, FtlcTy::I32, false);
                        self.emit_binop(BinOp::And, FtlcTy::I32, s32, self.emit_const(FtlcTy::I32, mask))
                    }
                } else {
                    let (sv, sl) = self.lower_operand(&scalar_op);
                    let (si, st) = self.val_as_scalar(sv, sl);
                    let sc = if matches!(lane_ty, FtlcTy::F32 | FtlcTy::F64) {
                        si
                    } else {
                        self.coerce_int(si, st, lane_ty, signed)
                    };
                    self.emit_scalar_splat_vec(vty, lane_ty, sc)
                };
                if dual_128 {
                    let Some((a0, a1)) = load_vec_pair(self, &a_root) else { return false; };
                    let r0 = self.emit_vec_binop_general(op, FtlcTy::V128, lane_ty, signed, a0, vb);
                    let r1 = self.emit_vec_binop_general(op, FtlcTy::V128, lane_ty, signed, a1, vb);
                    let al = dst_align.min(16).max(1);
                    self.emit_store(FtlcTy::V128, dst_ptr, r0, al);
                    self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, al);
                } else {
                    let Some(va) = load_vec(self, &a_root) else { return false; };
                    let res = self.emit_vec_binop_general(op, vty, lane_ty, signed, va, vb);
                    self.emit_store(vty, dst_ptr, res, dst_align.max(1));
                }
                true
            }
            ElemOp::BinSV { op, ref scalar, ref b } if b.index == 0 => {
                if !supported_vec_binop(op, lane_ty, signed, false, self.cx.has_avx2, self.cx.is_aarch64)
                    || matches!(op, MirBinOp::Shl | MirBinOp::Shr)
                {
                    return false;
                }
                for (k, fop) in fields.iter().enumerate() {
                    match trace_elem_op(fop, &mut earliest_def) {
                        Some(ElemOp::BinSV { op: ok, scalar: sk, b: bk })
                            if ok == op
                                && bk.index == k as u64
                                && same_base_place(&bk.root, &b.root)
                                && same_const_operand(&sk, scalar) => {}
                        _ => return false,
                    }
                }
                let mut roots = vec![b.root.local];
                if let Operand::Copy(sp) | Operand::Move(sp) = scalar {
                    roots.push(sp.local);
                }
                if has_clobber_after(earliest_def, &roots) {
                    return false;
                }
                let b_root = b.root;
                let scalar_op = scalar.clone();
                let (sv, sl) = self.lower_operand(&scalar_op);
                let (si, st) = self.val_as_scalar(sv, sl);
                let sc = if matches!(lane_ty, FtlcTy::F32 | FtlcTy::F64) {
                    si
                } else {
                    self.coerce_int(si, st, lane_ty, signed)
                };
                let va = self.emit_scalar_splat_vec(vty, lane_ty, sc);
                if dual_128 {
                    let Some((b0, b1)) = load_vec_pair(self, &b_root) else { return false; };
                    let r0 = self.emit_vec_binop_general(op, FtlcTy::V128, lane_ty, signed, va, b0);
                    let r1 = self.emit_vec_binop_general(op, FtlcTy::V128, lane_ty, signed, va, b1);
                    let al = dst_align.min(16).max(1);
                    self.emit_store(FtlcTy::V128, dst_ptr, r0, al);
                    self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, al);
                } else {
                    let Some(vb) = load_vec(self, &b_root) else { return false; };
                    let res = self.emit_vec_binop_general(op, vty, lane_ty, signed, va, vb);
                    self.emit_store(vty, dst_ptr, res, dst_align.max(1));
                }
                true
            }
            ElemOp::Un { op, ref a } if a.index == 0 => {
                let is_fp = matches!(lane_ty, FtlcTy::F32 | FtlcTy::F64);
                if !matches!((op, is_fp), (MirUnOp::Not, false) | (MirUnOp::Neg, false)) {
                    return false;
                }
                for (k, fop) in fields.iter().enumerate() {
                    match trace_elem_op(fop, &mut earliest_def) {
                        Some(ElemOp::Un { op: ok, a: ak })
                            if ok == op && ak.index == k as u64 && same_base_place(&ak.root, &a.root) => {}
                        _ => return false,
                    }
                }
                if has_clobber_after(earliest_def, &[a.root.local]) {
                    return false;
                }
                let a_root = a.root;
                let emit_un = |fx: &Self, v: *mut FtlcInst| -> *mut FtlcInst {
                    match op {
                        MirUnOp::Not => {
                            let ones = fx.emit_scalar_splat_vec(vty, FtlcTy::I32, fx.emit_const(FtlcTy::I32, -1));
                            unsafe {
                                (fx.api.emit_vbinop)(fx.ftlc_fn, fx.cur_bb, BinOp::Xor as u8, vty as u8, lane_ty as u8, v, ones)
                            }
                        }
                        MirUnOp::Neg => {
                            let zero = fx.emit_scalar_splat_vec(vty, FtlcTy::I32, fx.emit_const(FtlcTy::I32, 0));
                            unsafe {
                                (fx.api.emit_vbinop)(fx.ftlc_fn, fx.cur_bb, BinOp::Sub as u8, vty as u8, lane_ty as u8, zero, v)
                            }
                        }
                        _ => unreachable!(),
                    }
                };
                if dual_128 {
                    let Some((a0, a1)) = load_vec_pair(self, &a_root) else { return false; };
                    let r0 = emit_un(self, a0);
                    let r1 = emit_un(self, a1);
                    let al = dst_align.min(16).max(1);
                    self.emit_store(FtlcTy::V128, dst_ptr, r0, al);
                    self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, al);
                } else {
                    let Some(va) = load_vec(self, &a_root) else { return false; };
                    let res = emit_un(self, va);
                    self.emit_store(vty, dst_ptr, res, dst_align.max(1));
                }
                true
            }
            ElemOp::Cast { kind, ref a, src_elem_ty } if (self.cx.has_avx2 || self.cx.is_aarch64) && a.index == 0 => {
                let Some((src_lane_ty, src_elem_sz, src_signed)) = lane_scalar_ty(src_elem_ty) else {
                    return false;
                };
                // Collect cast operands across all fields
                let mut srcs: Vec<(LaneSrc<'tcx>, ty::Ty<'tcx>)> = Vec::with_capacity(fields.len());
                for fop in fields {
                    match trace_elem_op(fop, &mut earliest_def) {
                        Some(ElemOp::Cast { kind: kk, a: ak, src_elem_ty: st })
                            if kk == kind && st == src_elem_ty =>
                        {
                            srcs.push((ak, st));
                        }
                        _ => return false,
                    }
                }
                let emit_saturating_f32_to_u16_i32 = |fx: &Self, v_f32: *mut FtlcInst| -> *mut FtlcInst {
                    // Exact Rust `f32 as u16`: vmaxps(x, 0.0) turns NaN and negatives -> 0.0,
                    // vminps(..., 65535.0) clamps overflow/+inf -> 65535.0, then vcvttps2dq truncates.
                    let z = fx.emit_scalar_splat_vec(FtlcTy::V256, FtlcTy::F32, unsafe {
                        (fx.api.emit_fconst)(fx.ftlc_fn, fx.cur_bb, FtlcTy::F32 as u8, 0.0)
                    });
                    let hi = fx.emit_scalar_splat_vec(FtlcTy::V256, FtlcTy::F32, unsafe {
                        (fx.api.emit_fconst)(fx.ftlc_fn, fx.cur_bb, FtlcTy::F32 as u8, 65535.0)
                    });
                    let max_enc = 0x5Fi64 | (3 << VOP_PREFIX_SHIFT) | YMM3;
                    let min_enc = 0x5Di64 | (3 << VOP_PREFIX_SHIFT) | YMM3;
                    let cvt_enc = 0x5Bi64 | (2 << VOP_PREFIX_SHIFT) | VOP_UNARY | VOP_L256 | VOP_D256 | VOP_X256;
                    let c0 = unsafe {
                        let ops = [v_f32, z];
                        (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V256 as u8, FtlcTy::F32 as u8, max_enc, ops.as_ptr(), 2)
                    };
                    let c1 = unsafe {
                        let ops = [c0, hi];
                        (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V256 as u8, FtlcTy::F32 as u8, min_enc, ops.as_ptr(), 2)
                    };
                    unsafe {
                        let ops = [c1];
                        (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V256 as u8, FtlcTy::I32 as u8, cvt_enc, ops.as_ptr(), 1)
                    }
                };
                match (kind, src_lane_ty, src_signed, lane_ty, signed, n) {
                    // AArch64 NEON 128-bit [u8; 4] -> [f32; 4]
                    (mir::CastKind::IntToFloat, FtlcTy::I8, false, FtlcTy::F32, _, 4) if self.cx.is_aarch64 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 4 {
                            return false;
                        }
                        let w = self.emit_load(FtlcTy::I32, FtlcTy::I32, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                        let xmm = unsafe {
                            (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, 2, w)
                        };
                        let zx_enc = 0x31i64 | (1 << VOP_MAP_SHIFT) | VOP_UNARY; // vxtl u8 -> u32
                        let cvt_enc = 0x5Bi64 | (3 << VOP_PREFIX_SHIFT) | VOP_UNARY; // SCVTF.4S
                        let vi32 = unsafe {
                            let ops = [xmm];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, zx_enc, ops.as_ptr(), 1)
                        };
                        let vf32 = unsafe {
                            let ops = [vi32];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::F32 as u8, cvt_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V128, dst_ptr, vf32, dst_align.max(1));
                        true
                    }
                    // AArch64 NEON 128-bit [i32; 4] / [u32; 4] -> [f32; 4]
                    (mir::CastKind::IntToFloat, FtlcTy::I32, src_s, FtlcTy::F32, _, 4) if self.cx.is_aarch64 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 16 {
                            return false;
                        }
                        let va = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                        let cvt_enc = if src_s {
                            0x5Bi64 | (3 << VOP_PREFIX_SHIFT) | VOP_UNARY // SCVTF.4S
                        } else {
                            neon_misc_unary(true, true, 0, 13) // UCVTF.4S
                        };
                        let vf32 = unsafe {
                            let ops = [va];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::F32 as u8, cvt_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V128, dst_ptr, vf32, dst_align.max(1));
                        true
                    }
                    // AArch64 NEON 128-bit saturating [f32; 4] -> [i32; 4] / [u32; 4]
                    (mir::CastKind::FloatToInt, FtlcTy::F32, _, FtlcTy::I32, dst_s, 4) if self.cx.is_aarch64 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 16 {
                            return false;
                        }
                        let va = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                        let cvt_enc = neon_misc_unary(true, !dst_s, 2, 11); // FCVTZS.4S / FCVTZU.4S
                        let vi32 = unsafe {
                            let ops = [va];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, cvt_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V128, dst_ptr, vi32, dst_align.max(1));
                        true
                    }
                    // [u8; 8] -> [f32; 8] (AArch64 dual-128 NEON)
                    (mir::CastKind::IntToFloat, FtlcTy::I8, false, FtlcTy::F32, _, 8) if self.cx.is_aarch64 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 8 {
                            return false;
                        }
                        let sal = pa.layout.align.bytes().min(4).max(1) as u32;
                        let w0 = self.emit_load(FtlcTy::I32, FtlcTy::I32, false, pa.ptr, sal);
                        let w1 = self.emit_load(FtlcTy::I32, FtlcTy::I32, false, self.emit_ptr_add(pa.ptr, 4), sal);
                        let zx_enc = 0x31i64 | (1 << VOP_MAP_SHIFT) | VOP_UNARY; // vxtl u8 -> u32
                        let cvt_enc = 0x5Bi64 | (3 << VOP_PREFIX_SHIFT) | VOP_UNARY; // SCVTF.4S
                        let emit_half = |fx: &Self, w: *mut FtlcInst| -> *mut FtlcInst {
                            unsafe {
                                let xmm = (fx.api.emit_vsplat)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, 2, w);
                                let vi32 = (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, zx_enc, [xmm].as_ptr(), 1);
                                (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V128 as u8, FtlcTy::F32 as u8, cvt_enc, [vi32].as_ptr(), 1)
                            }
                        };
                        let r0 = emit_half(self, w0);
                        let r1 = emit_half(self, w1);
                        let al = dst_align.min(16).max(1);
                        self.emit_store(FtlcTy::V128, dst_ptr, r0, al);
                        self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, al);
                        true
                    }
                    // [i32; 8] / [u32; 8] -> [f32; 8] (AArch64 dual-128 NEON)
                    (mir::CastKind::IntToFloat, FtlcTy::I32, src_s, FtlcTy::F32, _, 8) if self.cx.is_aarch64 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 32 {
                            return false;
                        }
                        let sal = pa.layout.align.bytes().min(16).max(1) as u32;
                        let a0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pa.ptr, sal);
                        let a1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pa.ptr, 16), sal);
                        let cvt_enc = if src_s {
                            0x5Bi64 | (3 << VOP_PREFIX_SHIFT) | VOP_UNARY // SCVTF.4S
                        } else {
                            neon_misc_unary(true, true, 0, 13) // UCVTF.4S
                        };
                        let r0 = unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::F32 as u8, cvt_enc, [a0].as_ptr(), 1) };
                        let r1 = unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::F32 as u8, cvt_enc, [a1].as_ptr(), 1) };
                        let al = dst_align.min(16).max(1);
                        self.emit_store(FtlcTy::V128, dst_ptr, r0, al);
                        self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, al);
                        true
                    }
                    // [u8; 8] -> [f32; 8]
                    (mir::CastKind::IntToFloat, FtlcTy::I8, false, FtlcTy::F32, _, 8) if self.cx.has_avx2 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 8 {
                            return false;
                        }
                        let align = pa.layout.align.bytes().max(1) as u32;
                        let q = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, pa.ptr, align);
                        let xmm = unsafe {
                            (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I64 as u8, 2, q)
                        };
                        let zx_enc = 0x31i64 | (1 << VOP_MAP_SHIFT) | VOP_UNARY | VOP_L256 | VOP_D256; // vpmovzxbd ymm, xmm
                        let cvt_enc = 0x5Bi64 | (3 << VOP_PREFIX_SHIFT) | VOP_UNARY | VOP_L256 | VOP_D256 | VOP_X256; // vcvtdq2ps ymm, ymm
                        let vi32 = unsafe {
                            let ops = [xmm];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I32 as u8, zx_enc, ops.as_ptr(), 1)
                        };
                        let vf32 = unsafe {
                            let ops = [vi32];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::F32 as u8, cvt_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V256, dst_ptr, vf32, dst_align.max(1));
                        true
                    }
                    // [i32; 8] -> [f32; 8]
                    (mir::CastKind::IntToFloat, FtlcTy::I32, true, FtlcTy::F32, _, 8) if self.cx.has_avx2 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 32 {
                            return false;
                        }
                        let va = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                        let cvt_enc = 0x5Bi64 | (3 << VOP_PREFIX_SHIFT) | VOP_UNARY | VOP_L256 | VOP_D256 | VOP_X256;
                        let vf32 = unsafe {
                            let ops = [va];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::F32 as u8, cvt_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V256, dst_ptr, vf32, dst_align.max(1));
                        true
                    }
                    // [f32; 8] -> [u16; 8]
                    (mir::CastKind::FloatToInt, FtlcTy::F32, _, FtlcTy::I16, false, 8) if self.cx.has_avx2 => {
                        if !srcs.iter().enumerate().all(|(k, (sk, _))| sk.index == k as u64 && same_base_place(&sk.root, &a.root)) {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[a.root.local]) {
                            return false;
                        }
                        let a_root = a.root;
                        let pa = self.lower_place(a_root);
                        if pa.layout.size.bytes() != 32 {
                            return false;
                        }
                        let va = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                        let vi32 = emit_saturating_f32_to_u16_i32(self, va);
                        let pack_enc = 0x2Bi64 | (1 << VOP_MAP_SHIFT) | YMM3;
                        let perm_enc = 0x00i64 | (2 << VOP_MAP_SHIFT) | VOP_HAS_IMM | (0xD8i64 << VOP_IMM_SHIFT) | VOP_UNARY | VOP_W | VOP_L256 | VOP_D256 | VOP_X256;
                        let low128_enc = 0x6Fi64 | VOP_UNARY | VOP_VEX | VOP_X256;
                        let packed = unsafe {
                            let ops = [vi32, vi32];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, pack_enc, ops.as_ptr(), 2)
                        };
                        let permed = unsafe {
                            let ops = [packed];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, perm_enc, ops.as_ptr(), 1)
                        };
                        let lo = unsafe {
                            let ops = [permed];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I16 as u8, low128_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V128, dst_ptr, lo, dst_align.max(1));
                        true
                    }
                    // [f32; 16] (either one [f32; 16] or two [f32; 8] halves) -> [u16; 16]
                    (mir::CastKind::FloatToInt, FtlcTy::F32, _, FtlcTy::I16, false, 16) if self.cx.has_avx2 && src_elem_sz == 4 => {
                        let c0 = &srcs[0].0;
                        let c8 = &srcs[8].0;
                        let half0_ok = c0.index == 0
                            && (0..8).all(|k| srcs[k].0.index == k as u64 && same_base_place(&srcs[k].0.root, &c0.root));
                        let same_root_hi = c8.index == 8 && same_base_place(&c8.root, &c0.root);
                        let sep_root_hi = c8.index == 0 && !same_base_place(&c8.root, &c0.root);
                        let half1_ok = (same_root_hi || sep_root_hi)
                            && (0..8).all(|k| srcs[8 + k].0.index == c8.index + k as u64 && same_base_place(&srcs[8 + k].0.root, &c8.root));
                        if !half0_ok || !half1_ok {
                            return false;
                        }
                        if has_clobber_after(earliest_def, &[c0.root.local, c8.root.local]) {
                            return false;
                        }
                        let (r0, r1) = (c0.root, c8.root);
                        let p0 = self.lower_place(r0);
                        let (ptr0, ptr1, al0, al1) = if same_root_hi {
                            if p0.layout.size.bytes() != 64 {
                                return false;
                            }
                            let al = p0.layout.align.bytes().max(1) as u32;
                            (p0.ptr, self.emit_ptr_add(p0.ptr, 32), al, al)
                        } else {
                            let p1 = self.lower_place(r1);
                            if p0.layout.size.bytes() != 32 || p1.layout.size.bytes() != 32 {
                                return false;
                            }
                            (p0.ptr, p1.ptr, p0.layout.align.bytes().max(1) as u32, p1.layout.align.bytes().max(1) as u32)
                        };
                        let v0 = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, ptr0, al0);
                        let v1 = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, ptr1, al1);
                        let i0 = emit_saturating_f32_to_u16_i32(self, v0);
                        let i1 = emit_saturating_f32_to_u16_i32(self, v1);
                        let pack_enc = 0x2Bi64 | (1 << VOP_MAP_SHIFT) | YMM3;
                        let perm_enc = 0x00i64 | (2 << VOP_MAP_SHIFT) | VOP_HAS_IMM | (0xD8i64 << VOP_IMM_SHIFT) | VOP_UNARY | VOP_W | VOP_L256 | VOP_D256 | VOP_X256;
                        let packed = unsafe {
                            let ops = [i0, i1];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, pack_enc, ops.as_ptr(), 2)
                        };
                        let permed = unsafe {
                            let ops = [packed];
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, perm_enc, ops.as_ptr(), 1)
                        };
                        self.emit_store(FtlcTy::V256, dst_ptr, permed, dst_align.max(1));
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Recognize consecutive indexed stores `dst[0..N] = src_k as u16` (where `src_k` are
    /// contiguous `f32` lanes from one `[f32; 8]`/`[f32; 16]` or two `[f32; 8]` halves) and
    /// lower them directly to saturating AVX2 `vmaxps(0.0) -> vminps(65535.0) -> vcvttps2dq
    /// -> vpackusdw -> vpermq(0xD8)`.
    pub(crate) fn try_lower_consecutive_store_casts(
        &mut self,
        bb_stmts: &[mir::Statement<'tcx>],
        start_idx: usize,
    ) -> Option<usize> {
        if !self.cx.has_avx2 || start_idx + 8 > bb_stmts.len() {
            return None;
        }
        // Quick filter: start_idx must be either `dst_root[0] = ... as u16` or `tmp = src[0]`
        let first_assign = match &bb_stmts[start_idx].kind {
            StatementKind::Assign(a) => a.as_ref(),
            _ => return None,
        };
        let starts_at_store0 = strip_last_proj(self.cx.tcx, &first_assign.0)
            .map_or(false, |(_, idx)| idx == 0);
        let starts_at_load0 = first_assign.0.projection.is_empty()
            && matches!(
                &first_assign.1,
                Rvalue::Use(Operand::Copy(p) | Operand::Move(p), _)
                    if strip_last_proj(self.cx.tcx, p).map_or(false, |(_, idx)| idx == 0)
            );
        if !starts_at_store0 && !starts_at_load0 {
            return None;
        }

        let mut dst_root: Option<Place<'tcx>> = None;
        let mut expected_n: Option<usize> = None;
        let mut srcs: Vec<(Place<'tcx>, u64)> = Vec::with_capacity(16);
        let mut live_temps: HashMap<Local, (Place<'tcx>, u64)> = HashMap::new();
        let mut last_store_idx = start_idx;
        let mut dead_or_consumed: HashMap<Local, bool> = HashMap::new();

        for (rel, stmt) in bb_stmts[start_idx..].iter().enumerate() {
            let abs_idx = start_idx + rel;
            match &stmt.kind {
                StatementKind::StorageLive(_) | StatementKind::StorageDead(_) | StatementKind::Nop => {
                    if let StatementKind::StorageDead(l) = stmt.kind {
                        dead_or_consumed.insert(l, true);
                    }
                    continue;
                }
                StatementKind::Assign(assign) => {
                    let (pl, rv) = assign.as_ref();
                    // Intermediate temp load: `_t = copy/move src_root[k]` (where elem is f32)
                    if pl.projection.is_empty() {
                        if let Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp), _) = rv {
                            let st = self.monomorphize(sp.ty(self.mir, self.cx.tcx).ty);
                            if st == self.cx.tcx.types.f32 {
                                if let Some((sr, si)) = strip_last_proj(self.cx.tcx, sp) {
                                    live_temps.insert(pl.local, (sr, si));
                                    dead_or_consumed.insert(pl.local, false);
                                    continue;
                                }
                            }
                        }
                        return None;
                    }
                    // Store: `dst_root[k] = val as u16`
                    let Some((dr, di)) = strip_last_proj(self.cx.tcx, pl) else {
                        return None;
                    };
                    let dt = self.monomorphize(pl.ty(self.mir, self.cx.tcx).ty);
                    if dt != self.cx.tcx.types.u16 {
                        return None;
                    }
                    let Rvalue::Cast(mir::CastKind::FloatToInt, op, _) = rv else {
                        return None;
                    };
                    let src_ty = self.monomorphize(op.ty(self.mir, self.cx.tcx));
                    if src_ty != self.cx.tcx.types.f32 {
                        return None;
                    }
                    let (sr, si) = match op {
                        Operand::Move(sp) if sp.projection.is_empty() => {
                            let info = live_temps.remove(&sp.local)?;
                            dead_or_consumed.insert(sp.local, true);
                            info
                        }
                        Operand::Copy(sp) if sp.projection.is_empty() => {
                            let info = live_temps.get(&sp.local).copied()?;
                            info
                        }
                        Operand::Copy(sp) | Operand::Move(sp) => strip_last_proj(self.cx.tcx, sp)?,
                        _ => return None,
                    };
                    if let Some(ref existing_dr) = dst_root {
                        if !same_base_place(existing_dr, &dr) {
                            return None;
                        }
                    } else {
                        if di != 0 {
                            return None;
                        }
                        let dr_ty = self.monomorphize(dr.ty(self.mir, self.cx.tcx).ty);
                        let n = match dr_ty.kind() {
                            ty::Array(_, len) => len.try_to_target_usize(self.cx.tcx)? as usize,
                            _ => return None,
                        };
                        if n != 8 && n != 16 {
                            return None;
                        }
                        dst_root = Some(dr);
                        expected_n = Some(n);
                    }
                    if di != srcs.len() as u64 {
                        return None;
                    }
                    srcs.push((sr, si));
                    last_store_idx = abs_idx;
                    if Some(srcs.len()) == expected_n {
                        break;
                    }
                }
                _ => return None,
            }
        }

        let n = expected_n?;
        if srcs.len() != n {
            return None;
        }
        // Reject if any unconsumed temp from `live_temps` wasn't moved/dead.
        if dead_or_consumed.values().any(|&ok| !ok) {
            return None;
        }
        let dr = dst_root?;
        let (r0, i0) = srcs[0];
        if i0 != 0 || !(0..8).all(|k| srcs[k].1 == k as u64 && same_base_place(&srcs[k].0, &r0)) {
            return None;
        }
        let emit_sat_f32_to_u16_i32 = |fx: &Self, v_f32: *mut FtlcInst| -> *mut FtlcInst {
            let z = fx.emit_scalar_splat_vec(FtlcTy::V256, FtlcTy::F32, unsafe {
                (fx.api.emit_fconst)(fx.ftlc_fn, fx.cur_bb, FtlcTy::F32 as u8, 0.0)
            });
            let hi = fx.emit_scalar_splat_vec(FtlcTy::V256, FtlcTy::F32, unsafe {
                (fx.api.emit_fconst)(fx.ftlc_fn, fx.cur_bb, FtlcTy::F32 as u8, 65535.0)
            });
            let max_enc = 0x5Fi64 | (3 << VOP_PREFIX_SHIFT) | YMM3;
            let min_enc = 0x5Di64 | (3 << VOP_PREFIX_SHIFT) | YMM3;
            let cvt_enc = 0x5Bi64 | (2 << VOP_PREFIX_SHIFT) | VOP_UNARY | VOP_L256 | VOP_D256 | VOP_X256;
            let c0 = unsafe {
                let ops = [v_f32, z];
                (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V256 as u8, FtlcTy::F32 as u8, max_enc, ops.as_ptr(), 2)
            };
            let c1 = unsafe {
                let ops = [c0, hi];
                (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V256 as u8, FtlcTy::F32 as u8, min_enc, ops.as_ptr(), 2)
            };
            unsafe {
                let ops = [c1];
                (fx.api.emit_vop)(fx.ftlc_fn, fx.cur_bb, FtlcTy::V256 as u8, FtlcTy::I32 as u8, cvt_enc, ops.as_ptr(), 1)
            }
        };
        let pack_enc = 0x2Bi64 | (1 << VOP_MAP_SHIFT) | YMM3;
        let perm_enc = 0x00i64 | (2 << VOP_MAP_SHIFT) | VOP_HAS_IMM | (0xD8i64 << VOP_IMM_SHIFT) | VOP_UNARY | VOP_W | VOP_L256 | VOP_D256 | VOP_X256;

        if n == 8 {
            let p0 = self.lower_place(r0);
            if p0.layout.size.bytes() != 32 {
                return None;
            }
            let v0 = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, p0.ptr, p0.layout.align.bytes().max(1) as u32);
            let i0v = emit_sat_f32_to_u16_i32(self, v0);
            let packed = unsafe {
                let ops = [i0v, i0v];
                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, pack_enc, ops.as_ptr(), 2)
            };
            let permed = unsafe {
                let ops = [packed];
                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, perm_enc, ops.as_ptr(), 1)
            };
            let low128_enc = 0x6Fi64 | VOP_UNARY | VOP_VEX | VOP_X256;
            let lo = unsafe {
                let ops = [permed];
                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I16 as u8, low128_enc, ops.as_ptr(), 1)
            };
            let dst = self.lower_place(dr);
            if dst.layout.size.bytes() != 16 {
                return None;
            }
            self.emit_store(FtlcTy::V128, dst.ptr, lo, dst.layout.align.bytes().max(1) as u32);
            Some(last_store_idx + 1)
        } else {
            let (r1, i8) = srcs[8];
            let same_root_hi = i8 == 8 && same_base_place(&r1, &r0);
            let sep_root_hi = i8 == 0 && !same_base_place(&r1, &r0);
            if !(same_root_hi || sep_root_hi)
                || !(0..8).all(|k| srcs[8 + k].1 == i8 + k as u64 && same_base_place(&srcs[8 + k].0, &r1))
            {
                return None;
            }
            let p0 = self.lower_place(r0);
            let (ptr0, ptr1, al0, al1) = if same_root_hi {
                if p0.layout.size.bytes() != 64 {
                    return None;
                }
                let al = p0.layout.align.bytes().max(1) as u32;
                (p0.ptr, self.emit_ptr_add(p0.ptr, 32), al, al)
            } else {
                let p1 = self.lower_place(r1);
                if p0.layout.size.bytes() != 32 || p1.layout.size.bytes() != 32 {
                    return None;
                }
                (p0.ptr, p1.ptr, p0.layout.align.bytes().max(1) as u32, p1.layout.align.bytes().max(1) as u32)
            };
            // Load both source halves BEFORE storing to dst (sound even if aliased!)
            let v0 = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, ptr0, al0);
            let v1 = self.emit_load(FtlcTy::V256, FtlcTy::V256, false, ptr1, al1);
            let i0v = emit_sat_f32_to_u16_i32(self, v0);
            let i1v = emit_sat_f32_to_u16_i32(self, v1);
            let packed = unsafe {
                let ops = [i0v, i1v];
                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, pack_enc, ops.as_ptr(), 2)
            };
            let permed = unsafe {
                let ops = [packed];
                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, perm_enc, ops.as_ptr(), 1)
            };
            let dst = self.lower_place(dr);
            if dst.layout.size.bytes() != 32 {
                return None;
            }
            self.emit_store(FtlcTy::V256, dst.ptr, permed, dst.layout.align.bytes().max(1) as u32);
            Some(last_store_idx + 1)
        }
    }

    /// Recognize whole-function multi-block linear chains feeding a 16B/32B `AggregateKind::Array`
    /// return value:
    /// - Pattern 1: `N` `integer_min`/`integer_max` calls (`vpmin*`/`vpmax*`)
    /// - Pattern 2: `N` `if a[k] <= b[k] { !0 } else { 0 }` diamonds (`vpmin*` + `vpcmpeq*`)
    /// - Pattern 3: `N` `{Add,Sub,Mul}WithOverflow` + elided overflow `Assert` (`vpadd*`/`vpsub*`/`vpmull*`)
    /// - Pattern 4: `N` `{Shr,Shl}` + elided overflow `Assert` (uniform-splat fast path + cold scalar loop)
    pub(crate) fn try_lower_whole_fn_array_chain(&mut self) -> bool {
        let mir = self.mir;
        let ret_layout = self.local_layouts[0];
        if !matches!(ret_layout.size.bytes(), 16 | 32) {
            return false;
        }
        let dual_128 = self.cx.is_aarch64 && ret_layout.size.bytes() == 32;
        let vty = if dual_128 {
            FtlcTy::V128
        } else {
            let Some(v) = vec_ty_for_bytes(ret_layout.size.bytes(), self.cx.has_avx2) else {
                return false;
            };
            v
        };
        let n_bbs = mir.basic_blocks.len();
        if n_bbs < 4 || n_bbs > 64 {
            return false;
        }

        let valid_arg_root = |p: &Place<'tcx>| -> bool {
            p.local.as_usize() >= 1 && p.local.as_usize() <= mir.arg_count
        };

        // Pattern 1: linear chain bb0 -> bb1 -> ... -> bb_N where each bb_k calls integer_min/integer_max
        if let Some((is_max, lane_ty, signed, n_lanes, root_a, root_b, dst_local)) =
            self.match_linear_minmax_chain()
        {
            let _ = n_lanes;
            if !valid_arg_root(&root_a) || !valid_arg_root(&root_b) {
                return false;
            }
            if self.local_layouts[root_a.local.as_usize()].size.bytes() == 0 {
                return false;
            }
            let is_256 = vty == FtlcTy::V256;
            let ymm3 = if is_256 { YMM3 } else { 0 };
            let ext_ok = self.cx.has_avx2 || self.cx.is_aarch64;
            let enc = match (lane_ty, signed, is_max) {
                (FtlcTy::I8, false, false) => 0xDAi64 | ymm3,
                (FtlcTy::I8, false, true) => 0xDEi64 | ymm3,
                (FtlcTy::I8, true, false) if ext_ok => 0x38i64 | (1 << 8) | ymm3,
                (FtlcTy::I8, true, true) if ext_ok => 0x3Ci64 | (1 << 8) | ymm3,
                (FtlcTy::I16, false, false) if ext_ok => 0x3Ai64 | (1 << 8) | ymm3,
                (FtlcTy::I16, false, true) if ext_ok => 0x3Ei64 | (1 << 8) | ymm3,
                (FtlcTy::I16, true, false) => 0xEAi64 | ymm3,
                (FtlcTy::I16, true, true) => 0xEEi64 | ymm3,
                (FtlcTy::I32, false, false) if ext_ok => 0x3Bi64 | (1 << 8) | ymm3,
                (FtlcTy::I32, false, true) if ext_ok => 0x3Fi64 | (1 << 8) | ymm3,
                (FtlcTy::I32, true, false) if ext_ok => 0x39i64 | (1 << 8) | ymm3,
                (FtlcTy::I32, true, true) if ext_ok => 0x3Di64 | (1 << 8) | ymm3,
                _ => return false,
            };
            self.cur_bb = self.bb_map[0];
            let pa = self.lower_place(root_a);
            let pb = self.lower_place(root_b);
            if pa.layout.size.bytes() != ret_layout.size.bytes()
                || pb.layout.size.bytes() != ret_layout.size.bytes()
            {
                return false;
            }
            let dst_ptr = self.local_slots[dst_local.as_usize()].unwrap();
            if dual_128 {
                let aal = pa.layout.align.bytes().min(16).max(1) as u32;
                let bal = pb.layout.align.bytes().min(16).max(1) as u32;
                let dal = ret_layout.align.bytes().min(16).max(1) as u32;
                let va0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pa.ptr, aal);
                let va1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pa.ptr, 16), aal);
                let vb0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pb.ptr, bal);
                let vb1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pb.ptr, 16), bal);
                let r0 = unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, lane_ty as u8, enc, [va0, vb0].as_ptr(), 2) };
                let r1 = unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, lane_ty as u8, enc, [va1, vb1].as_ptr(), 2) };
                self.emit_store(FtlcTy::V128, dst_ptr, r0, dal);
                self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, dal);
            } else {
                let va = self.emit_load(vty, vty, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                let vb = self.emit_load(vty, vty, false, pb.ptr, pb.layout.align.bytes().max(1) as u32);
                let ops = [va, vb];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, lane_ty as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst_ptr, res, ret_layout.align.bytes().max(1) as u32);
            }
            self.emit_fn_return();
            for &fbb in &self.bb_map[1..] {
                if !fbb.is_null() {
                    unsafe { (self.api.emit_unreachable)(self.ftlc_fn, fbb) };
                }
            }
            return true;
        }

        // Pattern 2: linear chain of `if a[k] <= b[k] { !0 } else { 0 }` diamonds feeding Array aggregate
        if let Some((lane_ty, signed, root_a, root_b, dst_local)) = self.match_linear_cmple_chain() {
            if !valid_arg_root(&root_a) || !valid_arg_root(&root_b) {
                return false;
            }
            let is_256 = vty == FtlcTy::V256;
            let ymm3 = if is_256 { YMM3 } else { 0 };
            let ext_ok = self.cx.has_avx2 || self.cx.is_aarch64;
            let min_enc = match (lane_ty, signed) {
                (FtlcTy::I8, false) => 0xDAi64 | ymm3,
                (FtlcTy::I8, true) if ext_ok => 0x38i64 | (1 << 8) | ymm3,
                (FtlcTy::I16, false) if ext_ok => 0x3Ai64 | (1 << 8) | ymm3,
                (FtlcTy::I16, true) => 0xEAi64 | ymm3,
                (FtlcTy::I32, false) if ext_ok => 0x3Bi64 | (1 << 8) | ymm3,
                (FtlcTy::I32, true) if ext_ok => 0x39i64 | (1 << 8) | ymm3,
                _ => return false,
            };
            self.cur_bb = self.bb_map[0];
            let pa = self.lower_place(root_a);
            let pb = self.lower_place(root_b);
            if pa.layout.size.bytes() != ret_layout.size.bytes()
                || pb.layout.size.bytes() != ret_layout.size.bytes()
            {
                return false;
            }
            let dst_ptr = self.local_slots[dst_local.as_usize()].unwrap();
            if dual_128 {
                let aal = pa.layout.align.bytes().min(16).max(1) as u32;
                let bal = pb.layout.align.bytes().min(16).max(1) as u32;
                let dal = ret_layout.align.bytes().min(16).max(1) as u32;
                let va0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pa.ptr, aal);
                let va1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pa.ptr, 16), aal);
                let vb0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pb.ptr, bal);
                let vb1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pb.ptr, 16), bal);
                let vmin0 = unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, lane_ty as u8, min_enc, [va0, vb0].as_ptr(), 2) };
                let vmin1 = unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, lane_ty as u8, min_enc, [va1, vb1].as_ptr(), 2) };
                let m0 = unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, FtlcTy::V128 as u8, lane_ty as u8, vmin0, va0) };
                let m1 = unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, FtlcTy::V128 as u8, lane_ty as u8, vmin1, va1) };
                self.emit_store(FtlcTy::V128, dst_ptr, m0, dal);
                self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), m1, dal);
            } else {
                let va = self.emit_load(vty, vty, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                let vb = self.emit_load(vty, vty, false, pb.ptr, pb.layout.align.bytes().max(1) as u32);
                let ops = [va, vb];
                let vmin = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, lane_ty as u8, min_enc, ops.as_ptr(), 2)
                };
                // a <= b  iff  min(a, b) == a
                let mask = unsafe {
                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, vty as u8, lane_ty as u8, vmin, va)
                };
                self.emit_store(vty, dst_ptr, mask, ret_layout.align.bytes().max(1) as u32);
            }
            self.emit_fn_return();
            for &fbb in &self.bb_map[1..] {
                if !fbb.is_null() {
                    unsafe { (self.api.emit_unreachable)(self.ftlc_fn, fbb) };
                }
            }
            return true;
        }

        // Pattern 3: linear chain of {Add,Sub,Mul}WithOverflow + elided overflow Assert
        if !self.cx.tcx.sess.overflow_checks() {
            if let Some((base_op, lane_ty, signed, root_a, root_b, dst_local)) =
                self.match_linear_ovf_arith_chain()
            {
                if valid_arg_root(&root_a)
                    && valid_arg_root(&root_b)
                    && supported_vec_binop(base_op, lane_ty, signed, true, self.cx.has_avx2, self.cx.is_aarch64)
                {
                    self.cur_bb = self.bb_map[0];
                    let pa = self.lower_place(root_a);
                    let pb = self.lower_place(root_b);
                    if pa.layout.size.bytes() == ret_layout.size.bytes()
                        && pb.layout.size.bytes() == ret_layout.size.bytes()
                    {
                        let dst_ptr = self.local_slots[dst_local.as_usize()].unwrap();
                        if dual_128 {
                            let aal = pa.layout.align.bytes().min(16).max(1) as u32;
                            let bal = pb.layout.align.bytes().min(16).max(1) as u32;
                            let dal = ret_layout.align.bytes().min(16).max(1) as u32;
                            let va0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pa.ptr, aal);
                            let va1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pa.ptr, 16), aal);
                            let vb0 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, pb.ptr, bal);
                            let vb1 = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(pb.ptr, 16), bal);
                            let r0 = self.emit_vec_binop_general(base_op, FtlcTy::V128, lane_ty, signed, va0, vb0);
                            let r1 = self.emit_vec_binop_general(base_op, FtlcTy::V128, lane_ty, signed, va1, vb1);
                            self.emit_store(FtlcTy::V128, dst_ptr, r0, dal);
                            self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst_ptr, 16), r1, dal);
                        } else {
                            let va = self.emit_load(vty, vty, false, pa.ptr, pa.layout.align.bytes().max(1) as u32);
                            let vb = self.emit_load(vty, vty, false, pb.ptr, pb.layout.align.bytes().max(1) as u32);
                            let res = self.emit_vec_binop_general(base_op, vty, lane_ty, signed, va, vb);
                            self.emit_store(vty, dst_ptr, res, ret_layout.align.bytes().max(1) as u32);
                        }
                        self.emit_fn_return();
                        for &fbb in &self.bb_map[1..] {
                            if !fbb.is_null() {
                                unsafe { (self.api.emit_unreachable)(self.ftlc_fn, fbb) };
                            }
                        }
                        return true;
                    }
                }
            }
        }

        // Pattern 4: linear chain of {Shr,Shl} + elided overflow Assert
        // Emit compact uniform-splat fast path + cold scalar loop fallback so FTLC inlines
        // and folds e.g. `u16x16 >> u16x16::splat(8)` straight to `vpsrlw $8, %ymm0, %ymm0`.
        if !self.cx.tcx.sess.overflow_checks() && !self.cx.is_aarch64 {
            if let Some((shift_op, lane_ty, elem_sz, signed, n_lanes, root_a, root_b, dst_local)) =
                self.match_linear_shift_chain()
            {
                if valid_arg_root(&root_a)
                    && valid_arg_root(&root_b)
                    && supported_vec_binop(shift_op, lane_ty, signed, false, self.cx.has_avx2, self.cx.is_aarch64)
                {
                    self.cur_bb = self.bb_map[0];
                    let pa = self.lower_place(root_a);
                    let pb = self.lower_place(root_b);
                    if pa.layout.size.bytes() == ret_layout.size.bytes()
                        && pb.layout.size.bytes() == ret_layout.size.bytes()
                    {
                        let a_align = pa.layout.align.bytes().max(1) as u32;
                        let b_align = pb.layout.align.bytes().max(1) as u32;
                        let dst_align = ret_layout.align.bytes().max(1) as u32;
                        let dst_ptr = self.local_slots[dst_local.as_usize()].unwrap();
                        let mask = match lane_ty {
                            FtlcTy::I16 => 15i64,
                            FtlcTy::I32 => 31i64,
                            FtlcTy::I64 => 63i64,
                            _ => return false,
                        };
                        let vb = self.emit_load(vty, vty, false, pb.ptr, b_align);
                        let (low_ty, low_kind) = if matches!(lane_ty, FtlcTy::I64) {
                            (FtlcTy::I64, VTOINT_LOW64)
                        } else {
                            (FtlcTy::I32, VTOINT_LOW32)
                        };
                        let low = unsafe {
                            (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, low_ty as u8, low_kind, vb)
                        };
                        let lane0 = self.coerce_int(low, low_ty, lane_ty, false);
                        let splat_b = self.emit_scalar_splat_vec(vty, lane_ty, lane0);
                        let eq = unsafe {
                            (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, vty as u8, lane_ty as u8, vb, splat_b)
                        };
                        let mm = unsafe {
                            (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, VTOINT_MOVEMASK_B, eq)
                        };
                        let full_mask = if vty == FtlcTy::V256 { -1i64 } else { 0xFFFFi64 };
                        let is_uniform = self.emit_binop(
                            BinOp::Eq,
                            FtlcTy::I32,
                            mm,
                            self.emit_const(FtlcTy::I32, full_mask),
                        );

                        let fast_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        let slow_head_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        let slow_loop_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        let slow_body_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        let slow_done_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                        unsafe {
                            (self.api.block_set_cold)(slow_head_bb, 1);
                            (self.api.block_set_cold)(slow_loop_bb, 1);
                            (self.api.block_set_cold)(slow_body_bb, 1);
                            (self.api.block_set_cold)(slow_done_bb, 1);
                            (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, is_uniform, fast_bb, slow_head_bb);
                        }

                        // Fast path: uniform splat vector shift
                        self.cur_bb = fast_bb;
                        let va = self.emit_load(vty, vty, false, pa.ptr, a_align);
                        let c32 = self.coerce_int(lane0, lane_ty, FtlcTy::I32, false);
                        let cnt = self.emit_binop(BinOp::And, FtlcTy::I32, c32, self.emit_const(FtlcTy::I32, mask));
                        let res = self.emit_vec_binop_general(shift_op, vty, lane_ty, signed, va, cnt);
                        self.emit_store(vty, dst_ptr, res, dst_align);
                        self.emit_fn_return();

                        // Cold fallback: scalar lane-by-lane loop
                        self.cur_bb = slow_head_bb;
                        let idx_slot = unsafe { (self.api.emit_alloca)(self.ftlc_fn, self.cur_bb, 8, 8) };
                        self.emit_store(FtlcTy::I64, idx_slot, self.emit_const(FtlcTy::I64, 0), 8);
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, slow_loop_bb) };

                        self.cur_bb = slow_loop_bb;
                        let idx = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, idx_slot, 8);
                        let cont = self.emit_binop(
                            BinOp::Ult,
                            FtlcTy::I64,
                            idx,
                            self.emit_const(FtlcTy::I64, n_lanes as i64),
                        );
                        unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, cont, slow_body_bb, slow_done_bb) };

                        self.cur_bb = slow_body_bb;
                        let off = if elem_sz == 1 {
                            idx
                        } else {
                            self.emit_binop(BinOp::Mul, FtlcTy::I64, idx, self.emit_const(FtlcTy::I64, elem_sz as i64))
                        };
                        let ap = self.emit_binop(BinOp::Add, FtlcTy::I64, pa.ptr, off);
                        let bp = self.emit_binop(BinOp::Add, FtlcTy::I64, pb.ptr, off);
                        let dp = self.emit_binop(BinOp::Add, FtlcTy::I64, dst_ptr, off);
                        let op_ty = if matches!(lane_ty, FtlcTy::I64) { FtlcTy::I64 } else { FtlcTy::I32 };
                        let la = self.emit_load(lane_ty, lane_ty, signed, ap, elem_sz as u32);
                        let lb = self.emit_load(lane_ty, lane_ty, false, bp, elem_sz as u32);
                        let la_op = self.coerce_int(la, lane_ty, op_ty, signed);
                        let lb_op = self.coerce_int(lb, lane_ty, op_ty, false);
                        let lb_m = self.emit_binop(BinOp::And, op_ty, lb_op, self.emit_const(op_ty, mask));
                        let sbin = match (shift_op, signed) {
                            (MirBinOp::Shl, _) => BinOp::Shl,
                            (MirBinOp::Shr, true) => BinOp::Sar,
                            (MirBinOp::Shr, false) => BinOp::Shr,
                            _ => unreachable!(),
                        };
                        let sr = self.emit_binop(sbin, op_ty, la_op, lb_m);
                        let sv = self.coerce_int(sr, op_ty, lane_ty, false);
                        self.emit_store(lane_ty, dp, sv, elem_sz as u32);
                        let next_idx = self.emit_binop(BinOp::Add, FtlcTy::I64, idx, self.emit_const(FtlcTy::I64, 1));
                        self.emit_store(FtlcTy::I64, idx_slot, next_idx, 8);
                        unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, slow_loop_bb) };

                        self.cur_bb = slow_done_bb;
                        self.emit_fn_return();

                        for &fbb in &self.bb_map[1..] {
                            if !fbb.is_null() {
                                unsafe { (self.api.emit_unreachable)(self.ftlc_fn, fbb) };
                            }
                        }
                        return true;
                    }
                }
            }
        }

        false
    }

    fn match_ret_array_agg(&self, bb_data: &mir::BasicBlockData<'tcx>, lane_dsts: &[Local]) -> bool {
        let mut arr_local: Option<Local> = None;
        for s in &bb_data.statements {
            if let StatementKind::Assign(assign) = &s.kind {
                let (pl, rv) = assign.as_ref();
                if let Rvalue::Aggregate(kind, fields) = rv {
                    if matches!(kind.as_ref(), AggregateKind::Array(_)) && fields.len() == lane_dsts.len() {
                        for (k, fop) in fields.iter().enumerate() {
                            match fop {
                                Operand::Copy(p) | Operand::Move(p)
                                    if p.projection.is_empty() && p.local == lane_dsts[k] => {}
                                _ => return false,
                            }
                        }
                        if pl.projection.is_empty() {
                            arr_local = Some(pl.local);
                        }
                    }
                }
            }
        }
        let Some(arr_l) = arr_local else { return false; };
        arr_l == Local::from_usize(0)
            || bb_data.statements.iter().any(|s| match &s.kind {
                StatementKind::Assign(assign) => {
                    let (pl, rv) = assign.as_ref();
                    pl.local == Local::from_usize(0)
                        && matches!(rv, Rvalue::Aggregate(_, fs) if fs.len() == 1 && matches!(&fs[rustc_abi::FieldIdx::ZERO], Operand::Copy(p) | Operand::Move(p) if p.local == arr_l && p.projection.is_empty()))
                }
                _ => false,
            })
    }

    fn match_linear_ovf_arith_chain(
        &self,
    ) -> Option<(MirBinOp, FtlcTy, bool, Place<'tcx>, Place<'tcx>, Local)> {
        let mir = self.mir;
        let mut cur = BasicBlock::from_usize(0);
        let mut lmap: HashMap<Local, Place<'tcx>> = HashMap::new();
        let mut lane_dsts: Vec<Local> = Vec::new();
        let mut pending_pair: Option<Local> = None;
        let mut root_a: Option<Place<'tcx>> = None;
        let mut root_b: Option<Place<'tcx>> = None;
        let mut base_op: Option<MirBinOp> = None;
        let mut elem_info: Option<(FtlcTy, u64, bool)> = None;

        for step in 0..33u64 {
            let bb_data = &mir.basic_blocks[cur];
            let mut cur_pair: Option<Local> = None;
            let mut cur_op: Option<(MirBinOp, Place<'tcx>, Place<'tcx>, (FtlcTy, u64, bool))> = None;
            let mut got_pending = pending_pair.is_none();

            for s in &bb_data.statements {
                if let StatementKind::Assign(assign) = &s.kind {
                    let (pl, rv) = assign.as_ref();
                    if !pl.projection.is_empty() {
                        continue;
                    }
                    match rv {
                        Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp), _) => {
                            if let Some(pp) = pending_pair {
                                if sp.local == pp
                                    && sp.projection.len() == 1
                                    && matches!(sp.projection[0], PlaceElem::Field(fi, _) if fi == rustc_abi::FieldIdx::ZERO)
                                {
                                    lane_dsts.push(pl.local);
                                    got_pending = true;
                                    continue;
                                }
                            }
                            lmap.insert(pl.local, *sp);
                        }
                        Rvalue::BinaryOp(bop, ops)
                            if matches!(
                                bop,
                                MirBinOp::AddWithOverflow | MirBinOp::SubWithOverflow | MirBinOp::MulWithOverflow
                            ) =>
                        {
                            let mop = match bop {
                                MirBinOp::AddWithOverflow => MirBinOp::Add,
                                MirBinOp::SubWithOverflow => MirBinOp::Sub,
                                MirBinOp::MulWithOverflow => MirBinOp::Mul,
                                _ => unreachable!(),
                            };
                            let aty = self.monomorphize(ops.0.ty(mir, self.cx.tcx));
                            let einfo = lane_scalar_ty(aty)?;
                            if matches!(einfo.0, FtlcTy::F32 | FtlcTy::F64) {
                                return None;
                            }
                            let resolve_p = |op: &Operand<'tcx>| -> Option<(Place<'tcx>, u64)> {
                                let (Operand::Copy(p) | Operand::Move(p)) = op else { return None; };
                                let p = if p.projection.is_empty() { lmap.get(&p.local)? } else { p };
                                strip_last_proj(self.cx.tcx, p)
                            };
                            let (ra, ia) = resolve_p(&ops.0)?;
                            let (rb, ib) = resolve_p(&ops.1)?;
                            if ia != step || ib != step {
                                return None;
                            }
                            cur_pair = Some(pl.local);
                            cur_op = Some((mop, ra, rb, einfo));
                        }
                        _ => {}
                    }
                }
            }
            if !got_pending {
                return None;
            }

            match &bb_data.terminator.kind {
                TerminatorKind::Return => {
                    if cur_pair.is_some() {
                        return None;
                    }
                    let n = lane_dsts.len() as u64;
                    let (lane_ty, elem_sz, signed) = elem_info?;
                    if n == 0 || n * elem_sz != self.local_layouts[0].size.bytes() {
                        return None;
                    }
                    if !self.match_ret_array_agg(bb_data, &lane_dsts) {
                        return None;
                    }
                    return Some((base_op?, lane_ty, signed, root_a?, root_b?, Local::from_usize(0)));
                }
                TerminatorKind::Assert { target, msg, .. }
                    if self.cx.is_elided_overflow_assert(msg.as_ref()) =>
                {
                    let (mop, ra, rb, einfo) = cur_op?;
                    if let Some(bo) = base_op {
                        if bo != mop {
                            return None;
                        }
                    } else {
                        base_op = Some(mop);
                    }
                    if let Some(e) = elem_info {
                        if e != einfo {
                            return None;
                        }
                    } else {
                        elem_info = Some(einfo);
                    }
                    if let Some(ref p0) = root_a {
                        if !same_base_place(p0, &ra) {
                            return None;
                        }
                    } else {
                        root_a = Some(ra);
                    }
                    if let Some(ref p1) = root_b {
                        if !same_base_place(p1, &rb) {
                            return None;
                        }
                    } else {
                        root_b = Some(rb);
                    }
                    pending_pair = cur_pair;
                    cur = *target;
                }
                _ => return None,
            }
        }
        None
    }

    fn match_linear_shift_chain(
        &self,
    ) -> Option<(MirBinOp, FtlcTy, u64, bool, u64, Place<'tcx>, Place<'tcx>, Local)> {
        let mir = self.mir;
        let mut cur = BasicBlock::from_usize(0);
        let mut lmap: HashMap<Local, Place<'tcx>> = HashMap::new();
        let mut lane_dsts: Vec<Local> = Vec::new();
        let mut root_a: Option<Place<'tcx>> = None;
        let mut root_b: Option<Place<'tcx>> = None;
        let mut shift_op: Option<MirBinOp> = None;
        let mut elem_info: Option<(FtlcTy, u64, bool)> = None;

        for _step in 0..33u64 {
            let bb_data = &mir.basic_blocks[cur];
            let expected_shift_idx = lane_dsts.len() as u64;
            let mut got_shift = false;

            for s in &bb_data.statements {
                if let StatementKind::Assign(assign) = &s.kind {
                    let (pl, rv) = assign.as_ref();
                    if !pl.projection.is_empty() {
                        continue;
                    }
                    match rv {
                        Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp), _) => {
                            lmap.insert(pl.local, *sp);
                        }
                        Rvalue::BinaryOp(bop @ (MirBinOp::Shr | MirBinOp::Shl), ops) => {
                            let aty = self.monomorphize(ops.0.ty(mir, self.cx.tcx));
                            let einfo = lane_scalar_ty(aty)?;
                            if matches!(einfo.0, FtlcTy::F32 | FtlcTy::F64 | FtlcTy::I8) {
                                return None;
                            }
                            let resolve_p = |op: &Operand<'tcx>| -> Option<(Place<'tcx>, u64)> {
                                let (Operand::Copy(p) | Operand::Move(p)) = op else { return None; };
                                let p = if p.projection.is_empty() { lmap.get(&p.local)? } else { p };
                                strip_last_proj(self.cx.tcx, p)
                            };
                            let (ra, ia) = resolve_p(&ops.0)?;
                            let (rb, ib) = resolve_p(&ops.1)?;
                            if ia != expected_shift_idx || ib != expected_shift_idx {
                                return None;
                            }
                            if let Some(so) = shift_op {
                                if so != *bop {
                                    return None;
                                }
                            } else {
                                shift_op = Some(*bop);
                            }
                            if let Some(e) = elem_info {
                                if e != einfo {
                                    return None;
                                }
                            } else {
                                elem_info = Some(einfo);
                            }
                            if let Some(ref p0) = root_a {
                                if !same_base_place(p0, &ra) {
                                    return None;
                                }
                            } else {
                                root_a = Some(ra);
                            }
                            if let Some(ref p1) = root_b {
                                if !same_base_place(p1, &rb) {
                                    return None;
                                }
                            } else {
                                root_b = Some(rb);
                            }
                            lane_dsts.push(pl.local);
                            got_shift = true;
                        }
                        _ => {}
                    }
                }
            }

            match &bb_data.terminator.kind {
                TerminatorKind::Return => {
                    let n = lane_dsts.len() as u64;
                    let (lane_ty, elem_sz, signed) = elem_info?;
                    if n == 0 || n * elem_sz != self.local_layouts[0].size.bytes() {
                        return None;
                    }
                    if !self.match_ret_array_agg(bb_data, &lane_dsts) {
                        return None;
                    }
                    return Some((shift_op?, lane_ty, elem_sz, signed, n, root_a?, root_b?, Local::from_usize(0)));
                }
                TerminatorKind::Assert { target, msg, .. }
                    if self.cx.is_elided_overflow_assert(msg.as_ref()) =>
                {
                    if lane_dsts.is_empty() && got_shift {
                        return None;
                    }
                    cur = *target;
                }
                _ => return None,
            }
        }
        None
    }

    fn emit_fn_return(&self) {
        let ret_layout = self.local_layouts[0];
        match self.fn_abi.ret {
            crate::abi::RetAbi::Void | crate::abi::RetAbi::Indirect => unsafe {
                (self.api.emit_ret_void)(self.ftlc_fn, self.cur_bb);
            },
            crate::abi::RetAbi::Direct(rt) => {
                let slot = self.local_slots[0].unwrap();
                let r = if matches!(ret_layout.backend_repr, BackendRepr::SimdVector { .. }) {
                    self.emit_load(rt, rt, false, slot, ret_layout.align.bytes().max(1) as u32)
                } else {
                    let v = self.load_val_from_ptr(slot, ret_layout);
                    let (vi, vt) = self.val_as_scalar(v, ret_layout);
                    self.coerce_abi_scalar(vi, vt, rt)
                };
                unsafe { (self.api.emit_ret)(self.ftlc_fn, self.cur_bb, r) };
            }
            crate::abi::RetAbi::Pair(ta, tb) => {
                let slot = self.local_slots[0].unwrap();
                let (a, b) = self.load_abi_pair_from_ptr(slot, ret_layout, ta, tb);
                unsafe { (self.api.emit_ret2)(self.ftlc_fn, self.cur_bb, a, b) };
            }
            crate::abi::RetAbi::Multi(ts, count) => {
                let slot = self.local_slots[0].unwrap();
                let base_align = ret_layout.align.bytes().max(1) as u32;
                let mut vals = Vec::with_capacity(count as usize);
                let mut off = 0i64;
                for k in 0..(count as usize) {
                    let t = ts[k];
                    let sz = crate::mir_lower::ty_byte_size(t);
                    let ep = self.emit_ptr_add(slot, off);
                    vals.push(self.emit_load(t, t, false, ep, base_align.min(sz)));
                    off += sz as i64;
                }
                unsafe { (self.api.emit_ret_multi)(self.ftlc_fn, self.cur_bb, vals.as_ptr(), vals.len()) };
            }
        }
    }

    fn match_linear_minmax_chain(
        &self,
    ) -> Option<(bool, FtlcTy, bool, u64, Place<'tcx>, Place<'tcx>, Local)> {
        let mir = self.mir;
        let mut cur = BasicBlock::from_usize(0);
        let mut lane_dsts: Vec<Local> = Vec::new();
        let mut root_a: Option<Place<'tcx>> = None;
        let mut root_b: Option<Place<'tcx>> = None;
        let mut is_max_kind: Option<bool> = None;
        let mut elem_info: Option<(FtlcTy, u64, bool)> = None;

        for step in 0..32u64 {
            let bb_data = &mir.basic_blocks[cur];
            let mut lmap: HashMap<Local, Place<'tcx>> = HashMap::new();
            for s in &bb_data.statements {
                if let StatementKind::Assign(assign) = &s.kind {
                    let (pl, rv) = assign.as_ref();
                    if pl.projection.is_empty() {
                        if let Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp), _) = rv {
                            lmap.insert(pl.local, *sp);
                        }
                    }
                }
            }
            match &bb_data.terminator.kind {
                TerminatorKind::Call { func, args, destination, target: Some(next_bb), .. } if args.len() == 2 => {
                    let fty = self.monomorphize(func.ty(mir, self.cx.tcx));
                    let ty::FnDef(did, _) = fty.kind() else { return None; };
                    let name = self.cx.tcx.item_name(did);
                    let cur_is_max = match name.as_str() {
                        "integer_min" => false,
                        "integer_max" => true,
                        _ => return None,
                    };
                    if let Some(m) = is_max_kind {
                        if m != cur_is_max {
                            return None;
                        }
                    } else {
                        is_max_kind = Some(cur_is_max);
                    }
                    let arg_ty = self.monomorphize(args[0].node.ty(mir, self.cx.tcx));
                    let einfo = lane_scalar_ty(arg_ty)?;
                    if matches!(einfo.0, FtlcTy::F32 | FtlcTy::F64 | FtlcTy::I64) {
                        return None;
                    }
                    if let Some(e) = elem_info {
                        if e != einfo {
                            return None;
                        }
                    } else {
                        elem_info = Some(einfo);
                    }
                    let resolve_p = |op: &Operand<'tcx>| -> Option<(Place<'tcx>, u64)> {
                        let (Operand::Copy(p) | Operand::Move(p)) = op else { return None; };
                        let p = if p.projection.is_empty() { lmap.get(&p.local)? } else { p };
                        strip_last_proj(self.cx.tcx, p)
                    };
                    let (ra, ia) = resolve_p(&args[0].node)?;
                    let (rb, ib) = resolve_p(&args[1].node)?;
                    if ia != step || ib != step {
                        return None;
                    }
                    if let Some(ref p0) = root_a {
                        if !same_base_place(p0, &ra) {
                            return None;
                        }
                    } else {
                        root_a = Some(ra);
                    }
                    if let Some(ref p1) = root_b {
                        if !same_base_place(p1, &rb) {
                            return None;
                        }
                    } else {
                        root_b = Some(rb);
                    }
                    if !destination.projection.is_empty() {
                        return None;
                    }
                    lane_dsts.push(destination.local);
                    cur = *next_bb;
                }
                TerminatorKind::Return => {
                    let n = lane_dsts.len() as u64;
                    let (lane_ty, elem_sz, signed) = elem_info?;
                    if n * elem_sz != self.local_layouts[0].size.bytes() {
                        return None;
                    }
                    // Verify final block aggregates lane_dsts[0..n] directly into _0 (or local copied into _0)
                    let mut arr_local: Option<Local> = None;
                    for s in &bb_data.statements {
                        if let StatementKind::Assign(assign) = &s.kind {
                            let (pl, rv) = assign.as_ref();
                            if let Rvalue::Aggregate(kind, fields) = rv {
                                if matches!(kind.as_ref(), AggregateKind::Array(_)) && fields.len() == lane_dsts.len() {
                                    for (k, fop) in fields.iter().enumerate() {
                                        match fop {
                                            Operand::Copy(p) | Operand::Move(p)
                                                if p.projection.is_empty() && p.local == lane_dsts[k] => {}
                                            _ => return None,
                                        }
                                    }
                                    if pl.projection.is_empty() {
                                        arr_local = Some(pl.local);
                                    }
                                }
                            }
                        }
                    }
                    let arr_l = arr_local?;
                    // Confirm _0 is either arr_l or wraps arr_l directly
                    let ok_ret = arr_l == Local::from_usize(0)
                        || bb_data.statements.iter().any(|s| match &s.kind {
                            StatementKind::Assign(assign) => {
                                let (pl, rv) = assign.as_ref();
                                pl.local == Local::from_usize(0)
                                    && matches!(rv, Rvalue::Aggregate(_, fs) if fs.len() == 1 && matches!(&fs[rustc_abi::FieldIdx::ZERO], Operand::Copy(p) | Operand::Move(p) if p.local == arr_l && p.projection.is_empty()))
                            }
                            _ => false,
                        });
                    if !ok_ret {
                        return None;
                    }
                    return Some((is_max_kind?, lane_ty, signed, n, root_a?, root_b?, Local::from_usize(0)));
                }
                _ => return None,
            }
        }
        None
    }

    fn match_linear_cmple_chain(&self) -> Option<(FtlcTy, bool, Place<'tcx>, Place<'tcx>, Local)> {
        let mir = self.mir;
        let mut cur = BasicBlock::from_usize(0);
        let mut lane_dsts: Vec<Local> = Vec::new();
        let mut root_a: Option<Place<'tcx>> = None;
        let mut root_b: Option<Place<'tcx>> = None;
        let mut elem_info: Option<(FtlcTy, u64, bool)> = None;

        for step in 0..32u64 {
            let bb_data = &mir.basic_blocks[cur];
            // Final return block?
            if matches!(bb_data.terminator.kind, TerminatorKind::Return) {
                let n = lane_dsts.len() as u64;
                let (lane_ty, elem_sz, signed) = elem_info?;
                if n * elem_sz != self.local_layouts[0].size.bytes() {
                    return None;
                }
                let mut arr_local: Option<Local> = None;
                for s in &bb_data.statements {
                    if let StatementKind::Assign(assign) = &s.kind {
                        let (pl, rv) = assign.as_ref();
                        if let Rvalue::Aggregate(kind, fields) = rv {
                            if matches!(kind.as_ref(), AggregateKind::Array(_)) && fields.len() == lane_dsts.len() {
                                for (k, fop) in fields.iter().enumerate() {
                                    match fop {
                                        Operand::Copy(p) | Operand::Move(p)
                                            if p.projection.is_empty() && p.local == lane_dsts[k] => {}
                                        _ => return None,
                                    }
                                }
                                if pl.projection.is_empty() {
                                    arr_local = Some(pl.local);
                                }
                            }
                        }
                    }
                }
                let arr_l = arr_local?;
                let ok_ret = arr_l == Local::from_usize(0)
                    || bb_data.statements.iter().any(|s| match &s.kind {
                        StatementKind::Assign(assign) => {
                            let (pl, rv) = assign.as_ref();
                            pl.local == Local::from_usize(0)
                                && matches!(rv, Rvalue::Aggregate(_, fs) if fs.len() == 1 && matches!(&fs[rustc_abi::FieldIdx::ZERO], Operand::Copy(p) | Operand::Move(p) if p.local == arr_l && p.projection.is_empty()))
                        }
                        _ => false,
                    });
                if !ok_ret {
                    return None;
                }
                return Some((lane_ty, signed, root_a?, root_b?, Local::from_usize(0)));
            }

            // Diamond block: compute `cond = Le(a[step], b[step])`, switchInt(cond) -> [0: false_bb, otherwise: true_bb]
            let TerminatorKind::SwitchInt { discr, targets } = &bb_data.terminator.kind else {
                return None;
            };
            let (Operand::Copy(cond_p) | Operand::Move(cond_p)) = discr else { return None; };
            if !cond_p.projection.is_empty() {
                return None;
            }
            let mut lmap: HashMap<Local, Place<'tcx>> = HashMap::new();
            let mut cmp_def: Option<(&Operand<'tcx>, &Operand<'tcx>, ty::Ty<'tcx>)> = None;
            for s in &bb_data.statements {
                if let StatementKind::Assign(assign) = &s.kind {
                    let (pl, rv) = assign.as_ref();
                    if pl.projection.is_empty() {
                        match rv {
                            Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp), _) => {
                                lmap.insert(pl.local, *sp);
                            }
                            Rvalue::BinaryOp(MirBinOp::Le, ops) if pl.local == cond_p.local => {
                                let aty = self.monomorphize(ops.0.ty(mir, self.cx.tcx));
                                cmp_def = Some((&ops.0, &ops.1, aty));
                            }
                            _ => {}
                        }
                    }
                }
            }
            let (aop, bop, aty) = cmp_def?;
            let einfo = lane_scalar_ty(aty)?;
            if matches!(einfo.0, FtlcTy::F32 | FtlcTy::F64 | FtlcTy::I64) {
                return None;
            }
            if let Some(e) = elem_info {
                if e != einfo {
                    return None;
                }
            } else {
                elem_info = Some(einfo);
            }
            let resolve_p = |op: &Operand<'tcx>| -> Option<(Place<'tcx>, u64)> {
                let (Operand::Copy(p) | Operand::Move(p)) = op else { return None; };
                let p = if p.projection.is_empty() { lmap.get(&p.local)? } else { p };
                strip_last_proj(self.cx.tcx, p)
            };
            let (ra, ia) = resolve_p(aop)?;
            let (rb, ib) = resolve_p(bop)?;
            if ia != step || ib != step {
                return None;
            }
            if let Some(ref p0) = root_a {
                if !same_base_place(p0, &ra) {
                    return None;
                }
            } else {
                root_a = Some(ra);
            }
            if let Some(ref p1) = root_b {
                if !same_base_place(p1, &rb) {
                    return None;
                }
            } else {
                root_b = Some(rb);
            }
            let mut it = targets.iter();
            let Some((val, arm_bb)) = it.next() else { return None; };
            if it.next().is_some() {
                return None;
            }
            let other_bb = targets.otherwise();
            let (false_bb, true_bb) = if val == 0 {
                (arm_bb, other_bb)
            } else if val == 1 {
                (other_bb, arm_bb)
            } else {
                return None;
            };
            let expect_all_ones = match einfo.0 {
                FtlcTy::I8 => 0xFFu128,
                FtlcTy::I16 => 0xFFFFu128,
                FtlcTy::I32 => 0xFFFF_FFFFu128,
                _ => return None,
            };
            let read_const_assign = |bb: BasicBlock| -> Option<(Local, u128, BasicBlock)> {
                let bd = &mir.basic_blocks[bb];
                let TerminatorKind::Goto { target, .. } = bd.terminator.kind else { return None; };
                let mut res = None;
                for s in &bd.statements {
                    if let StatementKind::Assign(assign) = &s.kind {
                        let (pl, rv) = assign.as_ref();
                        if pl.projection.is_empty() {
                            if let Rvalue::Use(op, _) = rv {
                                let v = self.cx.eval_const_int_operand(self.instance, op)?;
                                res = Some((pl.local, v, target));
                            } else {
                                return None;
                            }
                        } else {
                            return None;
                        }
                    }
                }
                res
            };
            let (tl, tv, tnext) = read_const_assign(true_bb)?;
            let (fl, fv, fnext) = read_const_assign(false_bb)?;
            if tl != fl || tnext != fnext || tv != expect_all_ones || fv != 0 {
                return None;
            }
            lane_dsts.push(tl);
            cur = tnext;
        }
        None
    }
}
