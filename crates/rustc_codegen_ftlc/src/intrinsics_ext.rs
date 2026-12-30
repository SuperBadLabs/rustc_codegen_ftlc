use crate::abi;
use crate::mir_lower::{ty_byte_size, ty_is_signed, FnCx, PlaceRef, Val};
use ftlc_sys::{AtomicOp, BinOp, FtlcInst, OvfKind, Ty as FtlcTy, UnOp};
use rustc_abi::BackendRepr;
use rustc_middle::mir::{BinOp as MirBinOp, Operand};
use rustc_middle::ty::layout::TyAndLayout;
use rustc_middle::ty;
use rustc_span::Spanned;

impl<'a, 'tcx> FnCx<'a, 'tcx> {
    pub(crate) fn val_as_i128(&self, val: Val, layout: TyAndLayout<'tcx>) -> (*mut FtlcInst, *mut FtlcInst) {
        match val {
            Val::Pair(lo, _, hi, _) => (lo, hi),
            Val::ByRef(p) => {
                let (lo, _, hi, _) = self.load_pair_from_ptr(p, layout);
                (lo, hi)
            }
            Val::Scalar(v, vt) => {
                let lo = self.coerce_int(v, vt, FtlcTy::I64, false);
                let hi = self.emit_const(FtlcTy::I64, 0);
                (lo, hi)
            }
            Val::Zst => (self.emit_const(FtlcTy::I64, 0), self.emit_const(FtlcTy::I64, 0)),
        }
    }

    pub(crate) fn lower_i128_binop(
        &mut self,
        op: MirBinOp,
        lv: Val,
        ll: TyAndLayout<'tcx>,
        rv: Val,
        rl: TyAndLayout<'tcx>,
        dst_layout: TyAndLayout<'tcx>,
    ) -> Val {
        let (alo, ahi) = self.val_as_i128(lv, ll);
        let signed = ty_is_signed(ll.ty);

        if matches!(op, MirBinOp::Shl | MirBinOp::ShlUnchecked | MirBinOp::Shr | MirBinOp::ShrUnchecked) {
            let (ri, rt) = self.val_as_scalar(rv, rl);
            let amt = self.emit_binop(
                BinOp::And,
                FtlcTy::I64,
                self.coerce_int(ri, rt, FtlcTy::I64, false),
                self.emit_const(FtlcTy::I64, 127),
            );
            let c64 = self.emit_const(FtlcTy::I64, 64);
            let c0 = self.emit_const(FtlcTy::I64, 0);
            let ge64 = self.emit_binop(BinOp::Uge, FtlcTy::I32, amt, c64);
            let is0 = self.emit_binop(BinOp::Eq, FtlcTy::I32, amt, c0);
            let sub64 = self.emit_binop(BinOp::Sub, FtlcTy::I64, amt, c64);
            let inv = self.emit_binop(BinOp::Sub, FtlcTy::I64, c64, amt);

            if matches!(op, MirBinOp::Shl | MirBinOp::ShlUnchecked) {
                let lo_small = self.emit_binop(BinOp::Shl, FtlcTy::I64, alo, amt);
                let hi_part1 = self.emit_binop(BinOp::Shl, FtlcTy::I64, ahi, amt);
                let hi_carry = self.emit_binop(BinOp::Shr, FtlcTy::I64, alo, inv);
                let hi_small_nz = self.emit_binop(BinOp::Or, FtlcTy::I64, hi_part1, hi_carry);
                let hi_small = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is0, ahi, hi_small_nz) };
                let hi_big = self.emit_binop(BinOp::Shl, FtlcTy::I64, alo, sub64);
                let lo = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge64, c0, lo_small) };
                let hi = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge64, hi_big, hi_small) };
                return Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64);
            } else {
                let hi_shift = if signed { BinOp::Sar } else { BinOp::Shr };
                let hi_small = self.emit_binop(hi_shift, FtlcTy::I64, ahi, amt);
                let lo_part1 = self.emit_binop(BinOp::Shr, FtlcTy::I64, alo, amt);
                let lo_carry = self.emit_binop(BinOp::Shl, FtlcTy::I64, ahi, inv);
                let lo_small_nz = self.emit_binop(BinOp::Or, FtlcTy::I64, lo_part1, lo_carry);
                let lo_small = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, is0, alo, lo_small_nz) };
                let lo_big = self.emit_binop(hi_shift, FtlcTy::I64, ahi, sub64);
                let hi_big = if signed {
                    self.emit_binop(BinOp::Sar, FtlcTy::I64, ahi, self.emit_const(FtlcTy::I64, 63))
                } else {
                    c0
                };
                let lo = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge64, lo_big, lo_small) };
                let hi = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, ge64, hi_big, hi_small) };
                return Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64);
            }
        }

        let (blo, bhi) = self.val_as_i128(rv, rl);
        match op {
            MirBinOp::Add | MirBinOp::AddUnchecked => {
                let lo = self.emit_binop(BinOp::Add, FtlcTy::I64, alo, blo);
                let carry32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, lo, alo);
                let carry = self.coerce_int(carry32, FtlcTy::I32, FtlcTy::I64, false);
                let hi1 = self.emit_binop(BinOp::Add, FtlcTy::I64, ahi, bhi);
                let hi = self.emit_binop(BinOp::Add, FtlcTy::I64, hi1, carry);
                Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64)
            }
            MirBinOp::Sub | MirBinOp::SubUnchecked => {
                let lo = self.emit_binop(BinOp::Sub, FtlcTy::I64, alo, blo);
                let borrow32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, alo, blo);
                let borrow = self.coerce_int(borrow32, FtlcTy::I32, FtlcTy::I64, false);
                let hi1 = self.emit_binop(BinOp::Sub, FtlcTy::I64, ahi, bhi);
                let hi = self.emit_binop(BinOp::Sub, FtlcTy::I64, hi1, borrow);
                Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64)
            }
            MirBinOp::Mul | MirBinOp::MulUnchecked => {
                let lo = self.emit_binop(BinOp::Mul, FtlcTy::I64, alo, blo);
                let hi_mul = self.emit_binop(BinOp::MulHU, FtlcTy::I64, alo, blo);
                let cross1 = self.emit_binop(BinOp::Mul, FtlcTy::I64, alo, bhi);
                let cross2 = self.emit_binop(BinOp::Mul, FtlcTy::I64, ahi, blo);
                let hi1 = self.emit_binop(BinOp::Add, FtlcTy::I64, hi_mul, cross1);
                let hi = self.emit_binop(BinOp::Add, FtlcTy::I64, hi1, cross2);
                Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64)
            }
            MirBinOp::Div | MirBinOp::Rem => {
                let sym = match (op, signed) {
                    (MirBinOp::Div, false) => "__udivti3",
                    (MirBinOp::Div, true) => "__divti3",
                    (MirBinOp::Rem, false) => "__umodti3",
                    (MirBinOp::Rem, true) => "__modti3",
                    _ => unreachable!(),
                };
                let f = self.cx.get_or_declare_extern_c(
                    sym,
                    FtlcTy::I64,
                    &[FtlcTy::I64, FtlcTy::I64, FtlcTy::I64, FtlcTy::I64],
                );
                let lo = unsafe {
                    (self.api.emit_call)(
                        self.ftlc_fn,
                        self.cur_bb,
                        f,
                        FtlcTy::I64 as u8,
                        [alo, ahi, blo, bhi].as_ptr(),
                        4,
                    )
                };
                let hi = unsafe { (self.api.emit_call_hi)(self.ftlc_fn, self.cur_bb, FtlcTy::I64 as u8, lo) };
                Val::Pair(lo, FtlcTy::I64, hi, FtlcTy::I64)
            }
            MirBinOp::BitAnd => Val::Pair(
                self.emit_binop(BinOp::And, FtlcTy::I64, alo, blo),
                FtlcTy::I64,
                self.emit_binop(BinOp::And, FtlcTy::I64, ahi, bhi),
                FtlcTy::I64,
            ),
            MirBinOp::BitOr => Val::Pair(
                self.emit_binop(BinOp::Or, FtlcTy::I64, alo, blo),
                FtlcTy::I64,
                self.emit_binop(BinOp::Or, FtlcTy::I64, ahi, bhi),
                FtlcTy::I64,
            ),
            MirBinOp::BitXor => Val::Pair(
                self.emit_binop(BinOp::Xor, FtlcTy::I64, alo, blo),
                FtlcTy::I64,
                self.emit_binop(BinOp::Xor, FtlcTy::I64, ahi, bhi),
                FtlcTy::I64,
            ),
            MirBinOp::Eq | MirBinOp::Ne => {
                let eq_lo = self.emit_binop(BinOp::Eq, FtlcTy::I32, alo, blo);
                let eq_hi = self.emit_binop(BinOp::Eq, FtlcTy::I32, ahi, bhi);
                let eq = self.emit_binop(BinOp::And, FtlcTy::I32, eq_lo, eq_hi);
                let res = if op == MirBinOp::Ne {
                    self.emit_binop(BinOp::Xor, FtlcTy::I32, eq, self.emit_const(FtlcTy::I32, 1))
                } else {
                    eq
                };
                Val::Scalar(self.coerce_int(res, FtlcTy::I32, FtlcTy::I8, false), FtlcTy::I8)
            }
            MirBinOp::Lt | MirBinOp::Le | MirBinOp::Gt | MirBinOp::Ge => {
                let (hi_cmp, lo_cmp) = match (op, signed) {
                    (MirBinOp::Lt, true) => (BinOp::Slt, BinOp::Ult),
                    (MirBinOp::Lt, false) => (BinOp::Ult, BinOp::Ult),
                    (MirBinOp::Le, true) => (BinOp::Slt, BinOp::Ule),
                    (MirBinOp::Le, false) => (BinOp::Ult, BinOp::Ule),
                    (MirBinOp::Gt, true) => (BinOp::Sgt, BinOp::Ugt),
                    (MirBinOp::Gt, false) => (BinOp::Ugt, BinOp::Ugt),
                    (MirBinOp::Ge, true) => (BinOp::Sgt, BinOp::Uge),
                    (MirBinOp::Ge, false) => (BinOp::Ugt, BinOp::Uge),
                    _ => unreachable!(),
                };
                let eq_hi = self.emit_binop(BinOp::Eq, FtlcTy::I32, ahi, bhi);
                let cmp_hi = self.emit_binop(hi_cmp, FtlcTy::I32, ahi, bhi);
                let cmp_lo = self.emit_binop(lo_cmp, FtlcTy::I32, alo, blo);
                let res = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, eq_hi, cmp_lo, cmp_hi) };
                Val::Scalar(self.coerce_int(res, FtlcTy::I32, FtlcTy::I8, false), FtlcTy::I8)
            }
            MirBinOp::Cmp => {
                let gt_v = self.lower_i128_binop(MirBinOp::Gt, lv, ll, rv, rl, dst_layout);
                let lt_v = self.lower_i128_binop(MirBinOp::Lt, lv, ll, rv, rl, dst_layout);
                let (gt, _) = self.val_as_scalar(gt_v, dst_layout);
                let (lt, _) = self.val_as_scalar(lt_v, dst_layout);
                let diff = self.emit_binop(BinOp::Sub, FtlcTy::I8, gt, lt);
                Val::Scalar(diff, FtlcTy::I8)
            }
            other => panic!("unsupported 128-bit binop {other:?}"),
        }
    }

    pub(crate) fn lower_i128_checked_binop(
        &mut self,
        op: MirBinOp,
        lv: Val,
        ll: TyAndLayout<'tcx>,
        rv: Val,
        rl: TyAndLayout<'tcx>,
        dst: PlaceRef<'tcx>,
    ) {
        let (alo, ahi) = self.val_as_i128(lv, ll);
        let (blo, bhi) = self.val_as_i128(rv, rl);
        let signed = ty_is_signed(ll.ty);
        let (rlo, rhi, ovf32) = match op {
            MirBinOp::AddWithOverflow => {
                let lo = self.emit_binop(BinOp::Add, FtlcTy::I64, alo, blo);
                let carry32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, lo, alo);
                let carry = self.coerce_int(carry32, FtlcTy::I32, FtlcTy::I64, false);
                let hi1 = self.emit_binop(BinOp::Add, FtlcTy::I64, ahi, bhi);
                let hi = self.emit_binop(BinOp::Add, FtlcTy::I64, hi1, carry);
                let ovf = if !signed {
                    let c1 = self.emit_binop(BinOp::Ult, FtlcTy::I32, hi1, ahi);
                    let c2 = self.emit_binop(BinOp::Ult, FtlcTy::I32, hi, hi1);
                    self.emit_binop(BinOp::Or, FtlcTy::I32, c1, c2)
                } else {
                    let x1 = self.emit_binop(BinOp::Xor, FtlcTy::I64, hi, ahi);
                    let x2 = self.emit_binop(BinOp::Xor, FtlcTy::I64, hi, bhi);
                    let a = self.emit_binop(BinOp::And, FtlcTy::I64, x1, x2);
                    self.emit_binop(BinOp::Slt, FtlcTy::I32, a, self.emit_const(FtlcTy::I64, 0))
                };
                (lo, hi, ovf)
            }
            MirBinOp::SubWithOverflow => {
                let lo = self.emit_binop(BinOp::Sub, FtlcTy::I64, alo, blo);
                let borrow32 = self.emit_binop(BinOp::Ult, FtlcTy::I32, alo, blo);
                let borrow = self.coerce_int(borrow32, FtlcTy::I32, FtlcTy::I64, false);
                let hi1 = self.emit_binop(BinOp::Sub, FtlcTy::I64, ahi, bhi);
                let hi = self.emit_binop(BinOp::Sub, FtlcTy::I64, hi1, borrow);
                let ovf = if !signed {
                    let b1 = self.emit_binop(BinOp::Ult, FtlcTy::I32, ahi, bhi);
                    let b2 = self.emit_binop(BinOp::Ult, FtlcTy::I32, hi1, borrow);
                    self.emit_binop(BinOp::Or, FtlcTy::I32, b1, b2)
                } else {
                    let x1 = self.emit_binop(BinOp::Xor, FtlcTy::I64, ahi, bhi);
                    let x2 = self.emit_binop(BinOp::Xor, FtlcTy::I64, ahi, hi);
                    let a = self.emit_binop(BinOp::And, FtlcTy::I64, x1, x2);
                    self.emit_binop(BinOp::Slt, FtlcTy::I32, a, self.emit_const(FtlcTy::I64, 0))
                };
                (lo, hi, ovf)
            }
            MirBinOp::MulWithOverflow => {
                let lo = self.emit_binop(BinOp::Mul, FtlcTy::I64, alo, blo);
                let hi_mul = self.emit_binop(BinOp::MulHU, FtlcTy::I64, alo, blo);
                let cross1 = self.emit_binop(BinOp::Mul, FtlcTy::I64, alo, bhi);
                let cross2 = self.emit_binop(BinOp::Mul, FtlcTy::I64, ahi, blo);
                let hi1 = self.emit_binop(BinOp::Add, FtlcTy::I64, hi_mul, cross1);
                let hi = self.emit_binop(BinOp::Add, FtlcTy::I64, hi1, cross2);
                let c0 = self.emit_const(FtlcTy::I64, 0);
                let ov = if signed {
                    let neg1 = self.emit_const(FtlcTy::I64, -1);
                    let a_big = self.emit_binop(
                        BinOp::And,
                        FtlcTy::I32,
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, ahi, c0),
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, ahi, neg1),
                    );
                    let b_big = self.emit_binop(
                        BinOp::And,
                        FtlcTy::I32,
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, bhi, c0),
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, bhi, neg1),
                    );
                    let both_big = self.emit_binop(BinOp::And, FtlcTy::I32, a_big, b_big);
                    let ov1 = unsafe { (self.api.emit_ovf)(self.ftlc_fn, self.cur_bb, OvfKind::MulSigned as u8, alo, bhi) };
                    let ov2 = unsafe { (self.api.emit_ovf)(self.ftlc_fn, self.cur_bb, OvfKind::MulSigned as u8, ahi, blo) };
                    self.emit_binop(BinOp::Or, FtlcTy::I32, both_big, self.emit_binop(BinOp::Or, FtlcTy::I32, ov1, ov2))
                } else {
                    let both_hi = self.emit_binop(
                        BinOp::And,
                        FtlcTy::I32,
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, ahi, c0),
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, bhi, c0),
                    );
                    let ov1 = self.emit_binop(BinOp::Ne, FtlcTy::I32, self.emit_binop(BinOp::MulHU, FtlcTy::I64, alo, bhi), c0);
                    let ov2 = self.emit_binop(BinOp::Ne, FtlcTy::I32, self.emit_binop(BinOp::MulHU, FtlcTy::I64, ahi, blo), c0);
                    self.emit_binop(BinOp::Or, FtlcTy::I32, both_hi, self.emit_binop(BinOp::Or, FtlcTy::I32, ov1, ov2))
                };
                (lo, hi, ov)
            }
            _ => unreachable!(),
        };
        let ovf8 = self.coerce_int(ovf32, FtlcTy::I32, FtlcTy::I8, false);
        let f0_off = dst.layout.fields.offset(0).bytes() as i64;
        let f1_off = dst.layout.fields.offset(1).bytes() as i64;
        let p0 = self.emit_ptr_add(dst.ptr, f0_off);
        self.emit_store(FtlcTy::I64, p0, rlo, 8);
        self.emit_store(FtlcTy::I64, self.emit_ptr_add(p0, 8), rhi, 8);
        let p1 = self.emit_ptr_add(dst.ptr, f1_off);
        self.emit_store(FtlcTy::I8, p1, ovf8, 1);
    }

    pub(crate) fn try_lower_atomic_or_simd_intrinsic(
        &mut self,
        name: &str,
        substs: ty::GenericArgs<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        dst: PlaceRef<'tcx>,
        dst_place: rustc_middle::mir::Place<'tcx>,
    ) -> bool {
        // ---- Atomics ----
        if name.starts_with("atomic_") {
            return self.lower_atomic_intrinsic(name, substs, args, dst);
        }
        // ---- SIMD (used by hashbrown / std::collections::HashMap / memchr / aho-corasick) ----
        if name.starts_with("simd_") {
            return self.lower_simd_intrinsic(name, substs, args, dst, dst_place);
        }
        false
    }

    fn lower_atomic_intrinsic(
        &mut self,
        name: &str,
        substs: ty::GenericArgs<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        dst: PlaceRef<'tcx>,
    ) -> bool {
        if name == "atomic_fence" || name == "atomic_singlethreadfence" {
            unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    AtomicOp::Fence as u8,
                    0,
                    FtlcTy::None as u8,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
            return true;
        }

        let elem_ty = substs.type_at(0);
        let elem_layout = self.cx.layout_of(elem_ty);
        let sz = elem_layout.size.bytes() as u32;
        let ft = abi::layout_scalar_ty(elem_layout).unwrap_or(FtlcTy::I64);

        let (pv, pl) = self.lower_operand(&args[0].node);
        let (ptr, _) = self.val_as_scalar(pv, pl);

        if name == "atomic_load" {
            let res = unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    AtomicOp::Load as u8,
                    sz,
                    FtlcTy::I64 as u8,
                    ptr,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            let v = self.coerce_int(res, FtlcTy::I64, ft, false);
            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(v, ft));
            return true;
        }

        if name == "atomic_store" {
            let (vv, vl) = self.lower_operand(&args[1].node);
            let (vi, vt) = self.val_as_scalar(vv, vl);
            let v64 = self.coerce_int(vi, vt, FtlcTy::I64, false);
            // Nightly core::intrinsics::atomic_store<T, const ORD: AtomicOrdering, const VOLATILE: bool>
            // AtomicOrdering: Relaxed = 0, Release = 1, Acquire = 2, AcqRel = 3, SeqCst = 4.
            // Use 1-cycle x86-64 TSO AtomicStore for Relaxed/Release; keep LOCK XCHG for SeqCst/unknown.
            let is_seq_cst = match substs.get(1).and_then(|g| g.as_const()) {
                Some(c) => {
                    let c = self.monomorphize(c);
                    match c.try_to_value() {
                        Some(vt) => match self.cx.tcx.valtree_to_const_val(vt) {
                            rustc_middle::mir::ConstValue::Scalar(s) => {
                                let ord = s.to_bits(rustc_abi::Size::from_bytes(1)).discard_err();
                                !matches!(ord, Some(0) | Some(1))
                            }
                            _ => true,
                        },
                        None => true,
                    }
                }
                None => true,
            };
            let op = if is_seq_cst { AtomicOp::Store } else { AtomicOp::StoreRelease };
            unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    op as u8,
                    sz,
                    FtlcTy::I64 as u8,
                    ptr,
                    v64,
                    std::ptr::null_mut(),
                );
            }
            return true;
        }

        if name == "atomic_cxchg" || name == "atomic_cxchgweak" {
            let (ev, el) = self.lower_operand(&args[1].node);
            let (nv, nl) = self.lower_operand(&args[2].node);
            let (ei, et) = self.val_as_scalar(ev, el);
            let (ni, nt) = self.val_as_scalar(nv, nl);
            let e64 = self.coerce_int(ei, et, FtlcTy::I64, false);
            let n64 = self.coerce_int(ni, nt, FtlcTy::I64, false);
            let old64 = unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    AtomicOp::Cas as u8,
                    sz,
                    FtlcTy::I64 as u8,
                    ptr,
                    n64,
                    e64,
                )
            };
            let old = self.coerce_int(old64, FtlcTy::I64, ft, false);
            let exp_coerced = self.coerce_int(ei, et, ft, false);
            let ok32 = self.emit_binop(BinOp::Eq, FtlcTy::I32, old, exp_coerced);
            let ok8 = self.coerce_int(ok32, FtlcTy::I32, FtlcTy::I8, false);
            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Pair(old, ft, ok8, FtlcTy::I8));
            return true;
        }

        // RMW ops: xchg, xadd, xsub, and, nand, or, xor, max/min/umax/umin
        let (vv, vl) = self.lower_operand(&args[1].node);
        let (vi, vt) = self.val_as_scalar(vv, vl);
        let v64 = if name == "atomic_xsub" {
            let neg = self.emit_unop(UnOp::Neg, vt, vi);
            self.coerce_int(neg, vt, FtlcTy::I64, false)
        } else {
            self.coerce_int(vi, vt, FtlcTy::I64, false)
        };

        let aop = match name {
            "atomic_xchg" => Some(AtomicOp::Xchg),
            "atomic_xadd" | "atomic_xsub" => Some(AtomicOp::Xadd),
            "atomic_and" => Some(AtomicOp::And),
            "atomic_nand" => Some(AtomicOp::Nand),
            "atomic_or" => Some(AtomicOp::Or),
            "atomic_xor" => Some(AtomicOp::Xor),
            _ => None,
        };
        if let Some(op) = aop {
            let old64 = unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    op as u8,
                    sz,
                    FtlcTy::I64 as u8,
                    ptr,
                    v64,
                    std::ptr::null_mut(),
                )
            };
            let old = self.coerce_int(old64, FtlcTy::I64, ft, false);
            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(old, ft));
            return true;
        }

        // CAS loop for atomic_max / min / umax / umin
        if matches!(name, "atomic_max" | "atomic_min" | "atomic_umax" | "atomic_umin") {
            let cmp_op = match name {
                "atomic_max" => BinOp::Sgt,
                "atomic_min" => BinOp::Slt,
                "atomic_umax" => BinOp::Ugt,
                "atomic_umin" => BinOp::Ult,
                _ => unreachable!(),
            };
            let cur_slot = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, 8, 8) };
            let init = unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    AtomicOp::Load as u8,
                    sz,
                    FtlcTy::I64 as u8,
                    ptr,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            self.emit_store(FtlcTy::I64, cur_slot, init, 8);
            let loop_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
            let done_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
            unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, loop_bb) };
            self.cur_bb = loop_bb;
            let cur64 = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, cur_slot, 8);
            let cur = self.coerce_int(cur64, FtlcTy::I64, ft, false);
            let val_c = self.coerce_int(vi, vt, ft, false);
            let take_val = self.emit_binop(cmp_op, FtlcTy::I32, val_c, cur);
            let next = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, ft as u8, take_val, val_c, cur) };
            let next64 = self.coerce_int(next, ft, FtlcTy::I64, false);
            let prev64 = unsafe {
                (self.api.emit_atomic)(
                    self.ftlc_fn,
                    self.cur_bb,
                    AtomicOp::Cas as u8,
                    sz,
                    FtlcTy::I64 as u8,
                    ptr,
                    next64,
                    cur64,
                )
            };
            self.emit_store(FtlcTy::I64, cur_slot, prev64, 8);
            let prev = self.coerce_int(prev64, FtlcTy::I64, ft, false);
            let ok = self.emit_binop(BinOp::Eq, FtlcTy::I32, prev, cur);
            unsafe { (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, ok, done_bb, loop_bb) };
            self.cur_bb = done_bb;
            let final_old = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, cur_slot, 8);
            let res = self.coerce_int(final_old, FtlcTy::I64, ft, false);
            self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, ft));
            return true;
        }
        false
    }

    pub(crate) fn simd_info(&self, layout: TyAndLayout<'tcx>) -> (usize, FtlcTy, bool) {
        match layout.backend_repr {
            BackendRepr::SimdVector { element, count: _ } => {
                let et = abi::scalar_to_ftlc_ty(element);
                let n = (layout.size.bytes() as usize) / (ty_byte_size(et) as usize);
                (n, et, abi::scalar_is_signed(element))
            }
            _ => panic!("expected SimdVector layout, got {:?}", layout.backend_repr),
        }
    }

    pub(crate) fn extract_const_simd_lanes(&self, op: &Operand<'tcx>, layout: TyAndLayout<'tcx>) -> Option<Vec<u64>> {
        self.extract_const_simd_lanes_with(op, layout, &self.bb_const_simd)
    }

    pub(crate) fn extract_const_simd_lanes_with(
        &self,
        op: &Operand<'tcx>,
        layout: TyAndLayout<'tcx>,
        map: &std::collections::HashMap<rustc_middle::mir::Local, Vec<u64>>,
    ) -> Option<Vec<u64>> {
        if let Operand::Copy(p) | Operand::Move(p) = op {
            if p.projection.is_empty() {
                if let Some(lanes) = map.get(&p.local) {
                    return Some(lanes.clone());
                }
            }
            return None;
        }
        let Operand::Constant(cbox) = op else { return None; };
        let c = self.instance.instantiate_mir_and_normalize_erasing_regions(
            self.cx.tcx,
            self.cx.typing_env(),
            ty::EarlyBinder::bind(self.cx.tcx, cbox.const_),
        );
        let cv = match c {
            rustc_middle::mir::Const::Val(cv, _) => cv,
            rustc_middle::mir::Const::Unevaluated(uv, _) => {
                self.cx.tcx.const_eval_resolve(self.cx.typing_env(), uv, rustc_span::DUMMY_SP).ok()?
            }
            rustc_middle::mir::Const::Ty(_, ct) => self.cx.tcx.valtree_to_const_val(ct.try_to_value()?),
        };
        let rustc_middle::mir::ConstValue::Indirect { alloc_id, offset } = cv else { return None; };
        let rustc_middle::mir::interpret::GlobalAlloc::Memory(alloc) = self.cx.tcx.global_alloc(alloc_id) else {
            return None;
        };
        let (n, et, _) = self.simd_info(layout);
        let esz = ty_byte_size(et) as usize;
        let start = offset.bytes() as usize;
        let bytes = alloc.inner().inspect_with_uninit_and_ptr_outside_interpreter(start..start + n * esz);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let s = &bytes[i * esz..(i + 1) * esz];
            let v = match esz {
                1 => s[0] as u64,
                2 => u16::from_le_bytes([s[0], s[1]]) as u64,
                4 => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as u64,
                8 => u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
                _ => return None,
            };
            out.push(v);
        }
        Some(out)
    }

    pub(crate) fn extract_const_simd_lanes_retyped(
        &self,
        local: rustc_middle::mir::Local,
        src_l: TyAndLayout<'tcx>,
        dst_l: TyAndLayout<'tcx>,
    ) -> Option<Vec<u64>> {
        self.retype_const_simd_lanes(local, src_l, dst_l, &self.bb_const_simd)
    }

    pub(crate) fn retype_const_simd_lanes(
        &self,
        local: rustc_middle::mir::Local,
        src_l: TyAndLayout<'tcx>,
        dst_l: TyAndLayout<'tcx>,
        map: &std::collections::HashMap<rustc_middle::mir::Local, Vec<u64>>,
    ) -> Option<Vec<u64>> {
        let src_lanes = map.get(&local)?;
        let (sn, set, _) = self.simd_info(src_l);
        let (dn, det, _) = self.simd_info(dst_l);
        let ssz = ty_byte_size(set) as usize;
        let dsz = ty_byte_size(det) as usize;
        if sn * ssz != dn * dsz {
            return None;
        }
        let mut bytes = Vec::with_capacity(sn * ssz);
        for &v in src_lanes {
            bytes.extend_from_slice(&v.to_le_bytes()[..ssz]);
        }
        let mut out = Vec::with_capacity(dn);
        for i in 0..dn {
            let s = &bytes[i * dsz..(i + 1) * dsz];
            let v = match dsz {
                1 => s[0] as u64,
                2 => u16::from_le_bytes([s[0], s[1]]) as u64,
                4 => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as u64,
                8 => u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
                _ => return None,
            };
            out.push(v);
        }
        Some(out)
    }

    fn uniform_simd_const_u64(&self, op: &Operand<'tcx>, layout: TyAndLayout<'tcx>) -> Option<u64> {
        let lanes = self.extract_const_simd_lanes(op, layout)?;
        let first = *lanes.first()?;
        if lanes.iter().all(|&v| v == first) { Some(first) } else { None }
    }

    pub(crate) fn native_vec_ty(&self, nbytes: u64) -> Option<FtlcTy> {
        match nbytes {
            16 => Some(FtlcTy::V128),
            32 if self.cx.has_avx2 => Some(FtlcTy::V256),
            _ => None,
        }
    }

    pub(crate) fn lower_simd_intrinsic(
        &mut self,
        name: &str,
        _substs: ty::GenericArgs<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        dst: PlaceRef<'tcx>,
        dst_place: rustc_middle::mir::Place<'tcx>,
    ) -> bool {
        const VOP_MAP_SHIFT: i64 = 8;
        const VOP_HAS_IMM: i64 = 1 << 12;
        const VOP_UNARY: i64 = 1 << 14;
        const VOP_L256: i64 = 1 << 15;
        const VOP_IMM_SHIFT: i64 = 16;
        const VOP_D256: i64 = 1 << 29;
        const VOP_X256: i64 = 1 << 30;
        const VOP_Y256: i64 = 1 << 31;
        const VOP_VEX: i64 = 1 << 33;
        const YMM3: i64 = VOP_L256 | VOP_D256 | VOP_X256 | VOP_Y256;

        match name {
            "simd_eq" | "simd_ne" | "simd_lt" | "simd_gt" | "simd_le" | "simd_ge" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (n, et, signed) = self.simd_info(al);
                let (_, dt, _) = self.simd_info(dst.layout);
                let is_fp = abi::is_float_ty(et);
                let native_cmp = !is_fp
                    && ty_byte_size(et) == ty_byte_size(dt)
                    && (et != FtlcTy::I64 || self.cx.has_avx2)
                    && (matches!(name, "simd_eq" | "simd_ne") || signed);
                if native_cmp {
                    if let Some(vty) = self.native_vec_ty(al.size.bytes()) {
                        let (a, _) = self.val_as_vec(av, al);
                        let (b, _) = self.val_as_vec(bv, bl);
                        let res = unsafe {
                            match name {
                                "simd_eq" => (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, vty as u8, et as u8, a, b),
                                "simd_ne" => {
                                    let eq = (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, vty as u8, et as u8, a, b);
                                    let m1 = self.emit_const(FtlcTy::I32, -1);
                                    let ones = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, m1);
                                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Xor as u8, vty as u8, et as u8, eq, ones)
                                }
                                "simd_gt" => (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Sgt as u8, vty as u8, et as u8, a, b),
                                "simd_lt" => (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Sgt as u8, vty as u8, et as u8, b, a),
                                "simd_le" => {
                                    let gt = (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Sgt as u8, vty as u8, et as u8, a, b);
                                    let m1 = self.emit_const(FtlcTy::I32, -1);
                                    let ones = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, m1);
                                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Xor as u8, vty as u8, et as u8, gt, ones)
                                }
                                "simd_ge" => {
                                    let lt = (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Sgt as u8, vty as u8, et as u8, b, a);
                                    let m1 = self.emit_const(FtlcTy::I32, -1);
                                    let ones = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, m1);
                                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Xor as u8, vty as u8, et as u8, lt, ones)
                                }
                                _ => unreachable!(),
                            }
                        };
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let esz = ty_byte_size(et) as i64;
                let dsz = ty_byte_size(dt) as i64;
                let cmp_op = match (name, is_fp, signed) {
                    ("simd_eq", true, _) => BinOp::FEq,
                    ("simd_eq", false, _) => BinOp::Eq,
                    ("simd_ne", true, _) => BinOp::FNe,
                    ("simd_ne", false, _) => BinOp::Ne,
                    ("simd_lt", true, _) => BinOp::FLt,
                    ("simd_lt", false, true) => BinOp::Slt,
                    ("simd_lt", false, false) => BinOp::Ult,
                    ("simd_gt", true, _) => BinOp::FGt,
                    ("simd_gt", false, true) => BinOp::Sgt,
                    ("simd_gt", false, false) => BinOp::Ugt,
                    ("simd_le", true, _) => BinOp::FLe,
                    ("simd_le", false, true) => BinOp::Sle,
                    ("simd_le", false, false) => BinOp::Ule,
                    ("simd_ge", true, _) => BinOp::FGe,
                    ("simd_ge", false, true) => BinOp::Sge,
                    ("simd_ge", false, false) => BinOp::Uge,
                    _ => unreachable!(),
                };
                let all_ones = self.emit_const(dt, -1);
                let zero = self.emit_const(dt, 0);
                for i in 0..n {
                    let a_lane = self.emit_load(et, et, signed, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let b_lane = self.emit_load(et, et, signed, self.emit_ptr_add(bp, i as i64 * esz), esz as u32);
                    let c = self.emit_binop(cmp_op, FtlcTy::I32, a_lane, b_lane);
                    let m = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, dt as u8, c, all_ones, zero) };
                    self.emit_store(dt, self.emit_ptr_add(dst.ptr, i as i64 * dsz), m, dsz as u32);
                }
                true
            }
            "simd_bitmask" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (n, et, _) = self.simd_info(al);
                let dt = abi::layout_scalar_ty(dst.layout).unwrap_or(FtlcTy::I64);
                let vtoint_kind = match et {
                    FtlcTy::I8 => Some(0i64),  // VToIntKind::MoveMaskB
                    FtlcTy::I32 => Some(1i64), // VToIntKind::MoveMaskPs
                    FtlcTy::I64 => Some(2i64), // VToIntKind::MoveMaskPd
                    _ => None,
                };
                if let (Some(_vty), Some(kind)) = (self.native_vec_ty(al.size.bytes()), vtoint_kind) {
                    let (a, _) = self.val_as_vec(av, al);
                    let m32 = unsafe { (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, kind, a) };
                    let res = self.coerce_int(m32, FtlcTy::I32, dt, false);
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, dt));
                    return true;
                }
                let ap = self.val_as_ptr(av, al);
                let esz = ty_byte_size(et) as i64;
                let mut acc = self.emit_const(FtlcTy::I64, 0);
                let c0 = self.emit_const(et, 0);
                for i in 0..n {
                    let lane = self.emit_load(et, et, false, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let nz = self.emit_binop(BinOp::Ne, FtlcTy::I32, lane, c0);
                    let nz64 = self.coerce_int(nz, FtlcTy::I32, FtlcTy::I64, false);
                    let bit = if i == 0 {
                        nz64
                    } else {
                        self.emit_binop(BinOp::Shl, FtlcTy::I64, nz64, self.emit_const(FtlcTy::I64, i as i64))
                    };
                    acc = self.emit_binop(BinOp::Or, FtlcTy::I64, acc, bit);
                }
                let res = self.coerce_int(acc, FtlcTy::I64, dt, false);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, dt));
                true
            }
            "simd_and" | "simd_or" | "simd_xor" | "simd_add" | "simd_sub" | "simd_mul" | "simd_shl" | "simd_shr" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (n, et, signed) = self.simd_info(al);
                let is_fp = abi::is_float_ty(et);
                if let Some(vty) = self.native_vec_ty(al.size.bytes()) {
                    let ymm = if vty == FtlcTy::V256 { YMM3 } else { 0 };
                    let native_bop = match (name, is_fp) {
                        ("simd_and", false) => Some(BinOp::And),
                        ("simd_or", false) => Some(BinOp::Or),
                        ("simd_xor", false) => Some(BinOp::Xor),
                        ("simd_add", false) => Some(BinOp::Add),
                        ("simd_add", true) => Some(BinOp::FAdd),
                        ("simd_sub", false) => Some(BinOp::Sub),
                        ("simd_sub", true) => Some(BinOp::FSub),
                        ("simd_mul", true) => Some(BinOp::FMul),
                        _ => None,
                    };
                    if let Some(bop) = native_bop {
                        let (a, _) = self.val_as_vec(av, al);
                        let (b, _) = self.val_as_vec(bv, bl);
                        let res = unsafe {
                            (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, et as u8, a, b)
                        };
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                    if matches!(name, "simd_shl" | "simd_shr") && !is_fp && matches!(et, FtlcTy::I16 | FtlcTy::I32 | FtlcTy::I64) {
                        let is_sar = name == "simd_shr" && signed;
                        if !(is_sar && et == FtlcTy::I64) {
                            let bop = if name == "simd_shl" {
                                BinOp::Shl
                            } else if signed {
                                BinOp::Sar
                            } else {
                                BinOp::Shr
                            };
                            let shift_inst = if let Some(shift) = self.uniform_simd_const_u64(&args[1].node, bl) {
                                Some(self.emit_const(FtlcTy::I32, shift as i64))
                            } else if let Operand::Copy(p) | Operand::Move(p) = &args[1].node {
                                if p.projection.is_empty() {
                                    self.bb_splat_scalar.get(&p.local).map(|&(vi, vt)| self.coerce_int(vi, vt, FtlcTy::I32, false))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(sh_v) = shift_inst {
                                let (a, _) = self.val_as_vec(av, al);
                                let res = unsafe {
                                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, et as u8, a, sh_v)
                                };
                                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                                return true;
                            }
                            if self.cx.has_avx2 && matches!(et, FtlcTy::I32 | FtlcTy::I64) {
                                // Native AVX2 per-lane variable shift (vpsllvd/vq, vpsrlvd/vq, vpsravd)
                                let opc = match (name, signed) {
                                    ("simd_shl", _) => 0x47i64,
                                    ("simd_shr", false) => 0x45i64,
                                    _ => 0x46i64,
                                };
                                let wbit = if et == FtlcTy::I64 { 1i64 << 28 } else { 0 };
                                let enc = opc | (1 << VOP_MAP_SHIFT) | wbit | VOP_VEX | ymm;
                                let (a, _) = self.val_as_vec(av, al);
                                let (b, _) = self.val_as_vec(bv, bl);
                                let ops = [a, b];
                                let res = unsafe {
                                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 2)
                                };
                                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                                return true;
                            }
                            if et == FtlcTy::I16 {
                                // Pure-vector uniform-splat fast path + cold scalar fallback
                                // (AVX2 has no per-lane variable vpsrawv/vpsrlwv/vpsllwv).
                                let (a, _) = self.val_as_vec(av, al);
                                let (b, _) = self.val_as_vec(bv, bl);
                                let low32 = unsafe {
                                    (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, 4 /* Low32 */, b)
                                };
                                let lane0 = self.coerce_int(low32, FtlcTy::I32, FtlcTy::I16, false);
                                let splat_b = self.emit_scalar_splat_vec(vty, FtlcTy::I16, lane0);
                                let eq = unsafe {
                                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, vty as u8, FtlcTy::I16 as u8, b, splat_b)
                                };
                                let mm = unsafe {
                                    (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, 0 /* MoveMaskB */, eq)
                                };
                                let full_mask = if vty == FtlcTy::V256 { -1i64 } else { 0xFFFFi64 };
                                let is_uni = self.emit_binop(BinOp::Eq, FtlcTy::I32, mm, self.emit_const(FtlcTy::I32, full_mask));
                                let fast_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                                let slow_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                                let done_bb = unsafe { (self.api.func_add_block)(self.ftlc_fn) };
                                unsafe {
                                    (self.api.block_set_cold)(slow_bb, 1);
                                    (self.api.emit_condbr)(self.ftlc_fn, self.cur_bb, is_uni, fast_bb, slow_bb);
                                }
                                self.cur_bb = fast_bb;
                                let cnt = self.emit_binop(BinOp::And, FtlcTy::I32, low32, self.emit_const(FtlcTy::I32, 15));
                                let res = unsafe {
                                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, FtlcTy::I16 as u8, a, cnt)
                                };
                                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                                unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, done_bb) };
                                self.cur_bb = slow_bb;
                                let ap = self.val_as_ptr(av, al);
                                let bp = self.val_as_ptr(bv, bl);
                                for i in 0..n {
                                    let la = self.emit_load(FtlcTy::I16, FtlcTy::I16, signed, self.emit_ptr_add(ap, i as i64 * 2), 2);
                                    let lb = self.emit_load(FtlcTy::I16, FtlcTy::I16, false, self.emit_ptr_add(bp, i as i64 * 2), 2);
                                    let a32 = self.coerce_int(la, FtlcTy::I16, FtlcTy::I32, signed);
                                    let b32 = self.coerce_int(lb, FtlcTy::I16, FtlcTy::I32, false);
                                    let r32 = self.emit_binop(bop, FtlcTy::I32, a32, b32);
                                    let r16 = self.coerce_int(r32, FtlcTy::I32, FtlcTy::I16, false);
                                    self.emit_store(FtlcTy::I16, self.emit_ptr_add(dst.ptr, i as i64 * 2), r16, 2);
                                }
                                unsafe { (self.api.emit_br)(self.ftlc_fn, self.cur_bb, done_bb) };
                                self.cur_bb = done_bb;
                                return true;
                            }
                        }
                    }
                    if name == "simd_mul" && !is_fp && (et == FtlcTy::I16 || (et == FtlcTy::I32 && self.cx.has_avx2)) {
                        let (a, _) = self.val_as_vec(av, al);
                        let (b, _) = self.val_as_vec(bv, bl);
                        let enc = if et == FtlcTy::I16 {
                            0xD5 | ymm
                        } else {
                            0x40 | (1 << VOP_MAP_SHIFT) | ymm
                        };
                        let ops = [a, b];
                        let res = unsafe {
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 2)
                        };
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let esz = ty_byte_size(et) as i64;
                let bop = match (name, is_fp, signed) {
                    ("simd_and", false, _) => BinOp::And,
                    ("simd_or", false, _) => BinOp::Or,
                    ("simd_xor", false, _) => BinOp::Xor,
                    ("simd_add", false, _) => BinOp::Add,
                    ("simd_add", true, _) => BinOp::FAdd,
                    ("simd_sub", false, _) => BinOp::Sub,
                    ("simd_sub", true, _) => BinOp::FSub,
                    ("simd_mul", false, _) => BinOp::Mul,
                    ("simd_mul", true, _) => BinOp::FMul,
                    ("simd_shl", false, _) => BinOp::Shl,
                    ("simd_shr", false, true) => BinOp::Sar,
                    ("simd_shr", false, false) => BinOp::Shr,
                    _ => return false,
                };
                for i in 0..n {
                    let a_l = self.emit_load(et, et, signed, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let b_l = self.emit_load(et, et, signed, self.emit_ptr_add(bp, i as i64 * esz), esz as u32);
                    let r = if !is_fp && matches!(et, FtlcTy::I8 | FtlcTy::I16) {
                        let a_signed = signed && name == "simd_shr";
                        let a32 = self.coerce_int(a_l, et, FtlcTy::I32, a_signed);
                        let b32 = self.coerce_int(b_l, et, FtlcTy::I32, false);
                        let r32 = self.emit_binop(bop, FtlcTy::I32, a32, b32);
                        self.coerce_int(r32, FtlcTy::I32, et, false)
                    } else {
                        self.emit_binop(bop, et, a_l, b_l)
                    };
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), r, esz as u32);
                }
                true
            }
            "simd_shuffle" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (iv, il) = self.lower_operand(&args[2].node);
                let (n, et, _) = self.simd_info(al);
                let (m, _, _) = self.simd_info(dst.layout);
                let esz = ty_byte_size(et) as i64;
                let nbytes = (n as i64) * esz;
                if let (Some(idx_lanes), Some(vty)) = (
                    self.extract_const_simd_lanes(&args[2].node, il),
                    if al.size == dst.layout.size { self.native_vec_ty(dst.layout.size.bytes()) } else { None },
                ) {
                    // Build byte-level index map for 16-byte or 32-byte vector
                    let tot = dst.layout.size.bytes() as usize;
                    let esz_u = esz as usize;
                    let mut bidx = Vec::with_capacity(tot);
                    for &li in &idx_lanes {
                        let base = (li as usize) * esz_u;
                        for b in 0..esz_u {
                            bidx.push(base + b);
                        }
                    }
                    // Pattern 1: VPERM2I128 (32-byte vector permuting two 128-bit halves of (a, b))
                    if vty == FtlcTy::V256 && bidx.len() == 32 && self.cx.has_avx2 {
                        let check_half = |slice: &[usize]| -> Option<u8> {
                            let base = slice[0];
                            if base % 16 != 0 || base >= 64 {
                                return None;
                            }
                            if (0..16).all(|j| slice[j] == base + j) {
                                Some((base / 16) as u8)
                            } else {
                                None
                            }
                        };
                        if let (Some(lo_h), Some(hi_h)) = (check_half(&bidx[0..16]), check_half(&bidx[16..32])) {
                            let (a, _) = self.val_as_vec(av, al);
                            let (b, _) = self.val_as_vec(bv, bl);
                            let imm = ((hi_h << 4) | lo_h) as i64;
                            let enc = 0x46i64 | (2 << VOP_MAP_SHIFT) | VOP_HAS_IMM | (imm << VOP_IMM_SHIFT) | YMM3;
                            let ops = [a, b];
                            let res = unsafe {
                                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I64 as u8, enc, ops.as_ptr(), 2)
                            };
                            self.emit_store(FtlcTy::V256, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                            return true;
                        }
                    }
                    // Pattern 2: PALIGNR / VPALIGNR (16-byte or per-lane 32-byte byte shift)
                    if self.cx.has_avx2 && (bidx.len() == 16 || bidx.len() == 32) {
                        let is_palignr = |lo_off: usize, hi_off: usize| -> Option<usize> {
                            let k = bidx[0].checked_sub(lo_off)?;
                            if k > 16 {
                                return None;
                            }
                            let lanes128 = bidx.len() / 16;
                            for lane in 0..lanes128 {
                                for j in 0..16 {
                                    let expected = if j + k < 16 {
                                        lo_off + lane * 16 + j + k
                                    } else {
                                        hi_off + lane * 16 + (j + k - 16)
                                    };
                                    if bidx[lane * 16 + j] != expected {
                                        return None;
                                    }
                                }
                            }
                            Some(k)
                        };
                        let matched = if let Some(k) = is_palignr(0, bidx.len()) {
                            Some((false, k)) // a is low, b is high -> vpalignr(b, a, k)
                        } else if let Some(k) = is_palignr(bidx.len(), 0) {
                            Some((true, k))  // b is low, a is high -> vpalignr(a, b, k)
                        } else {
                            None
                        };
                        if let Some((swap_ab, k)) = matched {
                            let (a, _) = self.val_as_vec(av, al);
                            let (b, _) = self.val_as_vec(bv, bl);
                            let ymm = if vty == FtlcTy::V256 { YMM3 } else { 0 };
                            let enc = 0x0Fi64 | (2 << VOP_MAP_SHIFT) | VOP_HAS_IMM | ((k as i64) << VOP_IMM_SHIFT) | ymm;
                            let ops = if swap_ab { [a, b] } else { [b, a] };
                            let res = unsafe {
                                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                            };
                            self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                            return true;
                        }
                    }
                    // Pattern 3: in-lane VPSHUFB when all bytes come from one source (a or b)
                    // and stay within their own 128-bit lane.
                    if self.cx.has_avx2 && (bidx.len() == 16 || bidx.len() == 32) {
                        let all_a = bidx.iter().all(|&x| x < tot);
                        let all_b = bidx.iter().all(|&x| x >= tot && x < 2 * tot);
                        if all_a || all_b {
                            let base_off = if all_b { tot } else { 0 };
                            let mut mask_bytes = vec![0u8; tot];
                            let mut in_lane = true;
                            for lane in 0..(tot / 16) {
                                for j in 0..16 {
                                    let rel = bidx[lane * 16 + j] - base_off;
                                    if rel / 16 != lane {
                                        in_lane = false;
                                        break;
                                    }
                                    mask_bytes[lane * 16 + j] = (rel % 16) as u8;
                                }
                            }
                            if in_lane {
                                static PSHUFB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                                let seq = PSHUFB_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let gname = format!(".Lftlc_pshufb_{seq}");
                                let g = self.cx.ftlc.add_global(
                                    &gname,
                                    Some(&mask_bytes),
                                    mask_bytes.len() as u32,
                                    tot as u32,
                                    true,
                                    false,
                                    false,
                                    false,
                                );
                                let gaddr = unsafe { (self.api.emit_global_addr)(self.ftlc_fn, self.cur_bb, g) };
                                let mask_v = self.emit_load(vty, vty, false, gaddr, tot as u32);
                                let (src_v, _) = if all_b { self.val_as_vec(bv, bl) } else { self.val_as_vec(av, al) };
                                let ymm = if vty == FtlcTy::V256 { YMM3 } else { 0 };
                                let enc = 0x00i64 | (1 << VOP_MAP_SHIFT) | ymm;
                                let ops = [src_v, mask_v];
                                let res = unsafe {
                                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                                };
                                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                                return true;
                            }
                        }
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let ip = self.val_as_ptr(iv, il);
                let ab = unsafe { (self.api.emit_entry_alloca)(self.ftlc_fn, nbytes * 2, 16) };
                self.emit_memcopy(ab, ap, nbytes, 16);
                let ab_hi = self.emit_ptr_add(ab, nbytes);
                self.emit_memcopy(ab_hi, bp, nbytes, 16);
                for i in 0..m {
                    let idx32 = self.emit_load(FtlcTy::I32, FtlcTy::I32, false, self.emit_ptr_add(ip, (i as i64) * 4), 4);
                    let idx64 = self.coerce_int(idx32, FtlcTy::I32, FtlcTy::I64, false);
                    let off = if esz == 1 {
                        idx64
                    } else {
                        self.emit_binop(BinOp::Mul, FtlcTy::I64, idx64, self.emit_const(FtlcTy::I64, esz))
                    };
                    let src_p = self.emit_binop(BinOp::Add, FtlcTy::I64, ab, off);
                    let lane = self.emit_load(et, et, false, src_p, esz as u32);
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, (i as i64) * esz), lane, esz as u32);
                }
                true
            }
            "simd_splat" => {
                let (vv, vl) = self.lower_operand(&args[0].node);
                let (vi, vt) = self.val_as_scalar(vv, vl);
                let (n, et, _) = self.simd_info(dst.layout);
                if dst_place.projection.is_empty() {
                    if let Some(cv) = self.eval_const_int(&args[0].node) {
                        self.bb_const_simd.insert(dst_place.local, vec![cv as u64; n]);
                    } else if !abi::is_float_ty(vt) {
                        self.bb_splat_scalar.insert(dst_place.local, (vi, vt));
                    }
                }
                if let Some(vty) = self.native_vec_ty(dst.layout.size.bytes()) {
                    let res = if matches!(et, FtlcTy::I32 | FtlcTy::I64 | FtlcTy::F32 | FtlcTy::F64) {
                        let vc = if !abi::is_float_ty(vt) && !abi::is_float_ty(et) {
                            self.coerce_int(vi, vt, et, false)
                        } else {
                            vi
                        };
                        unsafe { (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, 0, vc) }
                    } else if self.cx.has_avx2 {
                        let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                        let lo = unsafe {
                            (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, 2, v32)
                        };
                        let opc = if et == FtlcTy::I8 { 0x78 } else { 0x79 };
                        let enc = opc
                            | (1 << VOP_MAP_SHIFT)
                            | VOP_UNARY
                            | VOP_VEX
                            | if vty == FtlcTy::V256 { VOP_L256 | VOP_D256 } else { 0 };
                        let ops = [lo];
                        unsafe { (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 1) }
                    } else {
                        // Pure SSE2 fallback for I8/I16 -> V128
                        let v32 = self.coerce_int(vi, vt, FtlcTy::I32, false);
                        let masked = self.emit_binop(
                            BinOp::And,
                            FtlcTy::I32,
                            v32,
                            self.emit_const(FtlcTy::I32, if et == FtlcTy::I8 { 0xFF } else { 0xFFFF }),
                        );
                        let mult = self.emit_const(FtlcTy::I32, if et == FtlcTy::I8 { 0x0101_0101 } else { 0x0001_0001 });
                        let rep = self.emit_binop(BinOp::Mul, FtlcTy::I32, masked, mult);
                        unsafe { (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, 0, rep) }
                    };
                    self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                    return true;
                }
                let esz = ty_byte_size(et) as i64;
                let v_c = if !abi::is_float_ty(vt) && !abi::is_float_ty(et) {
                    self.coerce_int(vi, vt, et, false)
                } else {
                    vi
                };
                for i in 0..n {
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), v_c, esz as u32);
                }
                true
            }
            "simd_extract" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (iv, il) = self.lower_operand(&args[1].node);
                let ap = self.val_as_ptr(av, al);
                let (ii, it) = self.val_as_scalar(iv, il);
                let (_, et, signed) = self.simd_info(al);
                let esz = ty_byte_size(et) as i64;
                let idx64 = self.coerce_int(ii, it, FtlcTy::I64, false);
                let off = self.emit_binop(BinOp::Mul, FtlcTy::I64, idx64, self.emit_const(FtlcTy::I64, esz));
                let ep = self.emit_binop(BinOp::Add, FtlcTy::I64, ap, off);
                let v = self.emit_load(et, et, signed, ep, esz as u32);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(v, et));
                true
            }
            "simd_insert" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (iv, il) = self.lower_operand(&args[1].node);
                let (vv, vl) = self.lower_operand(&args[2].node);
                let ap = self.val_as_ptr(av, al);
                self.emit_memcopy(dst.ptr, ap, al.size.bytes() as i64, al.align.bytes() as u32);
                let (ii, it) = self.val_as_scalar(iv, il);
                let (vi, vt) = self.val_as_scalar(vv, vl);
                let (_, et, _) = self.simd_info(al);
                let esz = ty_byte_size(et) as i64;
                let idx64 = self.coerce_int(ii, it, FtlcTy::I64, false);
                let off = self.emit_binop(BinOp::Mul, FtlcTy::I64, idx64, self.emit_const(FtlcTy::I64, esz));
                let ep = self.emit_binop(BinOp::Add, FtlcTy::I64, dst.ptr, off);
                let v_c = if !abi::is_float_ty(vt) && !abi::is_float_ty(et) {
                    self.coerce_int(vi, vt, et, false)
                } else {
                    vi
                };
                self.emit_store(et, ep, v_c, esz as u32);
                true
            }
            "simd_saturating_sub" | "simd_saturating_add" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (n, et, signed) = self.simd_info(al);
                let is_sub = name == "simd_saturating_sub";
                if let Some(vty) = self.native_vec_ty(al.size.bytes()) {
                    let opc = match (is_sub, signed, et) {
                        (true, false, FtlcTy::I8) => Some(0xD8i64),  // psubusb
                        (true, false, FtlcTy::I16) => Some(0xD9i64), // psubusw
                        (true, true, FtlcTy::I8) => Some(0xE8i64),   // psubsb
                        (true, true, FtlcTy::I16) => Some(0xE9i64),  // psubsw
                        (false, false, FtlcTy::I8) => Some(0xDCi64), // paddusb
                        (false, false, FtlcTy::I16) => Some(0xDDi64),// paddusw
                        (false, true, FtlcTy::I8) => Some(0xECi64),  // paddsb
                        (false, true, FtlcTy::I16) => Some(0xEDi64), // paddsw
                        _ => None,
                    };
                    if let Some(op) = opc {
                        let (a, _) = self.val_as_vec(av, al);
                        let (b, _) = self.val_as_vec(bv, bl);
                        let ymm = if vty == FtlcTy::V256 { YMM3 } else { 0 };
                        let ops = [a, b];
                        let res = unsafe {
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, op | ymm, ops.as_ptr(), 2)
                        };
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let esz = ty_byte_size(et) as i64;
                let (bop, okind) = match (is_sub, signed) {
                    (false, true) => (BinOp::Add, ftlc_sys::OvfKind::AddSigned),
                    (false, false) => (BinOp::Add, ftlc_sys::OvfKind::AddUnsigned),
                    (true, true) => (BinOp::Sub, ftlc_sys::OvfKind::SubSigned),
                    (true, false) => (BinOp::Sub, ftlc_sys::OvfKind::SubUnsigned),
                };
                let bits = ty_byte_size(et) * 8;
                for i in 0..n {
                    let ai = self.emit_load(et, et, signed, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let bi = self.emit_load(et, et, signed, self.emit_ptr_add(bp, i as i64 * esz), esz as u32);
                    let (raw, ovf) = self.emit_checked_int_binop(bop, okind, et, signed, ai, bi);
                    let sat = if !signed {
                        let clamp = if !is_sub {
                            if bits == 64 { -1i64 } else { (1i64 << bits) - 1 }
                        } else {
                            0i64
                        };
                        self.emit_const(et, clamp)
                    } else {
                        let max_v = if bits == 64 { i64::MAX } else { (1i64 << (bits - 1)) - 1 };
                        let min_v = if bits == 64 { i64::MIN } else { -(1i64 << (bits - 1)) };
                        let is_neg = self.emit_binop(BinOp::Slt, FtlcTy::I32, ai, self.emit_const(et, 0));
                        unsafe {
                            (self.api.emit_select)(
                                self.ftlc_fn,
                                self.cur_bb,
                                et as u8,
                                is_neg,
                                self.emit_const(et, min_v),
                                self.emit_const(et, max_v),
                            )
                        }
                    };
                    let r = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, et as u8, ovf, sat, raw) };
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), r, esz as u32);
                }
                true
            }
            "simd_reduce_or" | "simd_reduce_and" | "simd_reduce_xor" | "simd_reduce_add_ordered" | "simd_reduce_add_unordered" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let ap = self.val_as_ptr(av, al);
                let (n, et, signed) = self.simd_info(al);
                let esz = ty_byte_size(et) as i64;
                let bop = match name {
                    "simd_reduce_or" => BinOp::Or,
                    "simd_reduce_and" => BinOp::And,
                    "simd_reduce_xor" => BinOp::Xor,
                    _ => if abi::is_float_ty(et) { BinOp::FAdd } else { BinOp::Add },
                };
                let mut acc = self.emit_load(et, et, signed, ap, esz as u32);
                for i in 1..n {
                    let lane = self.emit_load(et, et, signed, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    acc = self.emit_binop(bop, et, acc, lane);
                }
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(acc, et));
                true
            }
            "simd_reduce_all" | "simd_reduce_any" => {
                let is_all = name == "simd_reduce_all";
                let (av, al) = self.lower_operand(&args[0].node);
                let (n, et, _) = self.simd_info(al);
                if let (Some(vty), FtlcTy::I8) = (self.native_vec_ty(al.size.bytes()), et) {
                    let (a, _) = self.val_as_vec(av, al);
                    let mask = unsafe { (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, 0, a) };
                    let res32 = if is_all {
                        let full = if vty == FtlcTy::V256 { -1i64 } else { 0xFFFFi64 };
                        self.emit_binop(BinOp::Eq, FtlcTy::I32, mask, self.emit_const(FtlcTy::I32, full))
                    } else {
                        self.emit_binop(BinOp::Ne, FtlcTy::I32, mask, self.emit_const(FtlcTy::I32, 0))
                    };
                    self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res32, FtlcTy::I32));
                    return true;
                }
                let ap = self.val_as_ptr(av, al);
                let esz = ty_byte_size(et) as i64;
                let mut acc = self.emit_load(et, et, false, ap, esz as u32);
                let comb = if is_all { BinOp::And } else { BinOp::Or };
                for i in 1..n {
                    let lane = self.emit_load(et, et, false, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    acc = self.emit_binop(comb, et, acc, lane);
                }
                let res32 = self.emit_binop(BinOp::Ne, FtlcTy::I32, acc, self.emit_const(et, 0));
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res32, FtlcTy::I32));
                true
            }
            "simd_cast" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (n, st, ssigned) = self.simd_info(al);
                let (_, dt, dsigned) = self.simd_info(dst.layout);
                let s_fp = abi::is_float_ty(st);
                let d_fp = abi::is_float_ty(dt);
                if self.cx.has_avx2 {
                    let sb = al.size.bytes();
                    let db = dst.layout.size.bytes();
                    // Same-width float <-> i32
                    if sb == db && matches!(sb, 16 | 32) {
                        if let Some(vty) = self.native_vec_ty(sb) {
                            let ymm = if vty == FtlcTy::V256 { VOP_L256 | VOP_D256 | VOP_X256 } else { 0 };
                            let enc_opt = match (st, ssigned, dt, dsigned) {
                                (FtlcTy::I32, true, FtlcTy::F32, _) => Some(0x5Bi64 | (3 << 10) | VOP_UNARY | ymm), // vcvtdq2ps
                                (FtlcTy::F32, _, FtlcTy::I32, true) => Some(0x5Bi64 | (2 << 10) | VOP_UNARY | ymm), // vcvttps2dq
                                _ => None,
                            };
                            if let Some(enc) = enc_opt {
                                let (a, _) = self.val_as_vec(av, al);
                                let ops = [a];
                                let res = unsafe {
                                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, dt as u8, enc, ops.as_ptr(), 1)
                                };
                                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                                return true;
                            }
                        }
                    }
                    // Widening 16B -> 32B integer casts (vpmovzxbw/sxbw/zxwd/sxwd)
                    if sb == 16 && db == 32 && !s_fp && !d_fp {
                        let enc_opt = match (st, ssigned, dt) {
                            (FtlcTy::I8, false, FtlcTy::I16) => Some(0x30i64),
                            (FtlcTy::I8, true, FtlcTy::I16) => Some(0x20i64),
                            (FtlcTy::I16, false, FtlcTy::I32) => Some(0x33i64),
                            (FtlcTy::I16, true, FtlcTy::I32) => Some(0x23i64),
                            _ => None,
                        };
                        if let Some(opc) = enc_opt {
                            let (a, _) = self.val_as_vec(av, al);
                            let enc = opc | (1 << VOP_MAP_SHIFT) | VOP_UNARY | VOP_L256 | VOP_D256;
                            let ops = [a];
                            let res = unsafe {
                                (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, dt as u8, enc, ops.as_ptr(), 1)
                            };
                            self.emit_store(FtlcTy::V256, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                            return true;
                        }
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let ssz = ty_byte_size(st) as i64;
                let dsz = ty_byte_size(dt) as i64;
                for i in 0..n {
                    let v = self.emit_load(st, st, ssigned, self.emit_ptr_add(ap, i as i64 * ssz), ssz as u32);
                    let c = match (s_fp, d_fp) {
                        (false, false) => self.coerce_int(v, st, dt, ssigned),
                        (true, true) => {
                            if st == dt { v } else if dt == FtlcTy::F64 { self.emit_unop(UnOp::FExt, FtlcTy::F64, v) } else { self.emit_unop(UnOp::FTrunc, FtlcTy::F32, v) }
                        }
                        (false, true) => {
                            let w = if ty_byte_size(st) < 4 { self.coerce_int(v, st, FtlcTy::I32, ssigned) } else { v };
                            self.emit_unop(if ssigned { UnOp::SIToF } else { UnOp::UIToF }, dt, w)
                        }
                        (true, false) => {
                            let w = if !dsigned && ty_byte_size(dt) < 8 { FtlcTy::I64 } else if ty_byte_size(dt) < 4 { FtlcTy::I32 } else { dt };
                            let iv = self.emit_unop(UnOp::FToSI, w, v);
                            self.coerce_int(iv, w, dt, false)
                        }
                    };
                    self.emit_store(dt, self.emit_ptr_add(dst.ptr, i as i64 * dsz), c, dsz as u32);
                }
                true
            }
            "simd_select" => {
                let (mv, ml) = self.lower_operand(&args[0].node);
                let (tv, tl) = self.lower_operand(&args[1].node);
                let (fv, fl) = self.lower_operand(&args[2].node);
                let (_, mt, _) = self.simd_info(ml);
                let (n, et, _) = self.simd_info(tl);
                if ml.size == tl.size
                    && tl.size == fl.size
                    && fl.size == dst.layout.size
                    && ty_byte_size(mt) == ty_byte_size(et)
                {
                    if let Some(vty) = self.native_vec_ty(dst.layout.size.bytes()) {
                        let (m, _) = self.val_as_vec(mv, ml);
                        let (t, _) = self.val_as_vec(tv, tl);
                        let (f, _) = self.val_as_vec(fv, fl);
                        let res = unsafe {
                            let ones = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, self.emit_const(FtlcTy::I32, -1));
                            let nm = (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Xor as u8, vty as u8, mt as u8, m, ones);
                            let p1 = (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::And as u8, vty as u8, mt as u8, m, t);
                            let p2 = (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::And as u8, vty as u8, mt as u8, nm, f);
                            (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Or as u8, vty as u8, mt as u8, p1, p2)
                        };
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                }
                let mp = self.val_as_ptr(mv, ml);
                let tp = self.val_as_ptr(tv, tl);
                let fp = self.val_as_ptr(fv, fl);
                let msz = ty_byte_size(mt) as i64;
                let esz = ty_byte_size(et) as i64;
                let c0 = self.emit_const(mt, 0);
                for i in 0..n {
                    let mlane = self.emit_load(mt, mt, false, self.emit_ptr_add(mp, i as i64 * msz), msz as u32);
                    let cond = self.emit_binop(BinOp::Ne, FtlcTy::I32, mlane, c0);
                    let tlane = self.emit_load(et, et, false, self.emit_ptr_add(tp, i as i64 * esz), esz as u32);
                    let flane = self.emit_load(et, et, false, self.emit_ptr_add(fp, i as i64 * esz), esz as u32);
                    let r = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, et as u8, cond, tlane, flane) };
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), r, esz as u32);
                }
                true
            }
            "simd_neg" | "simd_fabs" | "simd_fsqrt" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (n, et, _) = self.simd_info(al);
                let is_fp = abi::is_float_ty(et);
                if let Some(vty) = self.native_vec_ty(al.size.bytes()) {
                    let (a, _) = self.val_as_vec(av, al);
                    let res_opt = match (name, is_fp) {
                        ("simd_neg", false) => unsafe {
                            let z = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, self.emit_const(FtlcTy::I32, 0));
                            Some((self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Sub as u8, vty as u8, et as u8, z, a))
                        },
                        ("simd_neg", true) => unsafe {
                            let (it, sb) = if et == FtlcTy::F64 { (FtlcTy::I64, i64::MIN) } else { (FtlcTy::I32, i32::MIN as i64) };
                            let m = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, it as u8, 0, self.emit_const(it, sb));
                            Some((self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Xor as u8, vty as u8, it as u8, a, m))
                        },
                        ("simd_fabs", true) => unsafe {
                            let (it, am) = if et == FtlcTy::F64 { (FtlcTy::I64, i64::MAX) } else { (FtlcTy::I32, i32::MAX as i64) };
                            let m = (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, it as u8, 0, self.emit_const(it, am));
                            Some((self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::And as u8, vty as u8, it as u8, a, m))
                        },
                        ("simd_fsqrt", true) => unsafe {
                            let pfx = if et == FtlcTy::F32 { 3i64 << 10 } else { 0 };
                            let ymm = if vty == FtlcTy::V256 { VOP_L256 | VOP_D256 | VOP_X256 } else { 0 };
                            let enc = 0x51i64 | pfx | VOP_UNARY | ymm;
                            let ops = [a];
                            Some((self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 1))
                        },
                        _ => None,
                    };
                    if let Some(res) = res_opt {
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let esz = ty_byte_size(et) as i64;
                let uop = match (name, is_fp) {
                    ("simd_neg", true) => UnOp::FNeg,
                    ("simd_neg", false) => UnOp::Neg,
                    ("simd_fabs", _) => UnOp::FAbs,
                    ("simd_fsqrt", _) => UnOp::FSqrt,
                    _ => return false,
                };
                for i in 0..n {
                    let v = self.emit_load(et, et, false, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let r = self.emit_unop(uop, et, v);
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), r, esz as u32);
                }
                true
            }
            "simd_div" | "simd_rem" | "simd_fmin" | "simd_fmax" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (n, et, signed) = self.simd_info(al);
                let is_fp = abi::is_float_ty(et);
                if is_fp && matches!(name, "simd_div" | "simd_fmin" | "simd_fmax") {
                    if let Some(vty) = self.native_vec_ty(al.size.bytes()) {
                        let (a, _) = self.val_as_vec(av, al);
                        let (b, _) = self.val_as_vec(bv, bl);
                        let ymm3 = if vty == FtlcTy::V256 { YMM3 } else { 0 };
                        let pfx = if et == FtlcTy::F32 { 3i64 << 10 } else { 0 }; // 3=NP(ps), 0=66(pd)
                        let opc = match name {
                            "simd_div" => 0x5Ei64,
                            "simd_fmin" => 0x5Di64,
                            _ => 0x5Fi64,
                        };
                        let ops = [a, b];
                        let res = unsafe {
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, opc | pfx | ymm3, ops.as_ptr(), 2)
                        };
                        self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                        return true;
                    }
                }
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let esz = ty_byte_size(et) as i64;
                let bop = match (name, is_fp, signed) {
                    ("simd_div", true, _) => BinOp::FDiv,
                    ("simd_div", false, true) => BinOp::SDiv,
                    ("simd_div", false, false) => BinOp::UDiv,
                    ("simd_rem", false, true) => BinOp::SRem,
                    ("simd_rem", false, false) => BinOp::URem,
                    ("simd_fmin", true, _) => BinOp::FMin,
                    ("simd_fmax", true, _) => BinOp::FMax,
                    _ => return false,
                };
                for i in 0..n {
                    let a_l = self.emit_load(et, et, signed, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let b_l = self.emit_load(et, et, signed, self.emit_ptr_add(bp, i as i64 * esz), esz as u32);
                    let r = self.emit_binop(bop, et, a_l, b_l);
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), r, esz as u32);
                }
                true
            }
            "simd_fma" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (cv, cl) = self.lower_operand(&args[2].node);
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let cp = self.val_as_ptr(cv, cl);
                let (n, et, _) = self.simd_info(al);
                let esz = ty_byte_size(et) as i64;
                let cname = if et == FtlcTy::F32 { "fmaf" } else { "fma" };
                let f = self.cx.get_or_declare_extern_c(cname, et, &[et, et, et]);
                for i in 0..n {
                    let a_l = self.emit_load(et, et, false, self.emit_ptr_add(ap, i as i64 * esz), esz as u32);
                    let b_l = self.emit_load(et, et, false, self.emit_ptr_add(bp, i as i64 * esz), esz as u32);
                    let c_l = self.emit_load(et, et, false, self.emit_ptr_add(cp, i as i64 * esz), esz as u32);
                    let r = unsafe { (self.api.emit_call)(self.ftlc_fn, self.cur_bb, f, et as u8, [a_l, b_l, c_l].as_ptr(), 3) };
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i as i64 * esz), r, esz as u32);
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn try_lower_llvm_intrinsic(
        &mut self,
        sym: &str,
        args: &[Spanned<Operand<'tcx>>],
        dst: PlaceRef<'tcx>,
    ) -> bool {
        match sym {
            "llvm.x86.sse2.pause" => {
                let z = self.emit_const(FtlcTy::I64, 0);
                unsafe {
                    (self.api.emit_atomic)(
                        self.ftlc_fn,
                        self.cur_bb,
                        AtomicOp::Pause as u8,
                        0,
                        FtlcTy::None as u8,
                        z,
                        z,
                        z,
                    );
                }
                true
            }
            "llvm.x86.sse2.pmulhu.w" | "llvm.x86.sse2.pmulh.w" => {
                let signed = sym.ends_with("pmulh.w");
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let enc = if signed { 0xE5i64 } else { 0xE4i64 };
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I16 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.psad.bw" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let res = unsafe {
                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, 255, FtlcTy::V128 as u8, FtlcTy::I8 as u8, a, b)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.pmovmskb.128" | "llvm.x86.avx2.pmovmskb" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let mask = unsafe {
                    (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, 0 /* MoveMaskB */, a)
                };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(mask, FtlcTy::I32));
                true
            }
            "llvm.x86.ssse3.pshuf.b.128" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let enc = 0x00i64 | (1i64 << 8); // 66 0F 38 00 (pshufb / vpshufb xmm)
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.avx2.pshuf.b" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31);
                let enc = 0x00i64 | (1i64 << 8) | ymm3; // vpshufb ymm, ymm, ymm
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V256, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.avx.ldu.dq.256" | "llvm.x86.sse3.ldu.dq" => {
                let vty = if sym.contains("256") { FtlcTy::V256 } else { FtlcTy::V128 };
                let (pv, pl) = self.lower_operand(&args[0].node);
                let (ptr, _) = self.val_as_scalar(pv, pl);
                let v = self.emit_load(vty, vty, false, ptr, 1);
                self.emit_store(vty, dst.ptr, v, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.pmaxu.b" | "llvm.x86.avx2.pmaxu.b"
            | "llvm.x86.sse2.pminu.b" | "llvm.x86.avx2.pminu.b"
            | "llvm.x86.sse2.pmaxs.w" | "llvm.x86.avx2.pmaxs.w"
            | "llvm.x86.sse2.pmins.w" | "llvm.x86.avx2.pmins.w"
            | "llvm.x86.sse41.pmaxsb" | "llvm.x86.avx2.pmaxs.b"
            | "llvm.x86.sse41.pminsb" | "llvm.x86.avx2.pmins.b"
            | "llvm.x86.sse41.pmaxuw" | "llvm.x86.avx2.pmaxu.w"
            | "llvm.x86.sse41.pminuw" | "llvm.x86.avx2.pminu.w"
            | "llvm.x86.sse41.pmaxsd" | "llvm.x86.avx2.pmaxs.d"
            | "llvm.x86.sse41.pminsd" | "llvm.x86.avx2.pmins.d"
            | "llvm.x86.sse41.pmaxud" | "llvm.x86.avx2.pmaxu.d"
            | "llvm.x86.sse41.pminud" | "llvm.x86.avx2.pminu.d" => {
                let is_avx2 = sym.contains("avx2");
                let vty = if is_avx2 { FtlcTy::V256 } else { FtlcTy::V128 };
                let ymm3 = if is_avx2 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let (enc_base, et) = match sym {
                    s if s.ends_with("pmaxu.b") => (0xDEi64, FtlcTy::I8),
                    s if s.ends_with("pminu.b") => (0xDAi64, FtlcTy::I8),
                    s if s.ends_with("pmaxs.w") => (0xEEi64, FtlcTy::I16),
                    s if s.ends_with("pmins.w") => (0xEAi64, FtlcTy::I16),
                    s if s.ends_with("pmaxsb") || s.ends_with("pmaxs.b") => (0x3Ci64 | (1 << 8), FtlcTy::I8),
                    s if s.ends_with("pminsb") || s.ends_with("pmins.b") => (0x38i64 | (1 << 8), FtlcTy::I8),
                    s if s.ends_with("pmaxuw") || s.ends_with("pmaxu.w") => (0x3Ei64 | (1 << 8), FtlcTy::I16),
                    s if s.ends_with("pminuw") || s.ends_with("pminu.w") => (0x3Ai64 | (1 << 8), FtlcTy::I16),
                    s if s.ends_with("pmaxsd") || s.ends_with("pmaxs.d") => (0x3Di64 | (1 << 8), FtlcTy::I32),
                    s if s.ends_with("pminsd") || s.ends_with("pmins.d") => (0x39i64 | (1 << 8), FtlcTy::I32),
                    s if s.ends_with("pmaxud") || s.ends_with("pmaxu.d") => (0x3Fi64 | (1 << 8), FtlcTy::I32),
                    _ => (0x3Bi64 | (1 << 8), FtlcTy::I32),
                };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc_base | ymm3, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.packuswb.128" | "llvm.x86.avx2.packuswb"
            | "llvm.x86.sse2.packsswb.128" | "llvm.x86.avx2.packsswb"
            | "llvm.x86.sse2.packssdw.128" | "llvm.x86.avx2.packssdw"
            | "llvm.x86.sse41.packusdw" | "llvm.x86.avx2.packusdw" => {
                let is_avx2 = sym.contains("avx2");
                let vty = if is_avx2 { FtlcTy::V256 } else { FtlcTy::V128 };
                let ymm3 = if is_avx2 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let (enc_base, et) = if sym.contains("packuswb") {
                    (0x67i64, FtlcTy::I8)
                } else if sym.contains("packsswb") {
                    (0x63i64, FtlcTy::I8)
                } else if sym.contains("packssdw") {
                    (0x6Bi64, FtlcTy::I16)
                } else {
                    (0x2Bi64 | (1 << 8), FtlcTy::I16) // 66 0F 38 2B (packusdw / vpackusdw)
                };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc_base | ymm3, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.pclmulqdq" | "llvm.x86.pclmulqdq.256" | "llvm.x86.pclmulqdq.512" => {
                let imm = self.eval_const_int(&args[2].node).unwrap_or(0) as i64;
                if sym.ends_with("512") {
                    let (av, al) = self.lower_operand(&args[0].node);
                    let (bv, bl) = self.lower_operand(&args[1].node);
                    let ap = self.val_as_ptr(av, al);
                    let bp = self.val_as_ptr(bv, bl);
                    let enc = 0x44i64 | (2i64 << 8) | (1i64 << 12) | ((imm & 0xFF) << 16);
                    for lane in 0..4i64 {
                        let a = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(ap, lane * 16), 16);
                        let b = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(bp, lane * 16), 16);
                        let ops = [a, b];
                        let res = unsafe {
                            (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I64 as u8, enc, ops.as_ptr(), 2)
                        };
                        self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst.ptr, lane * 16), res, 16);
                    }
                    return true;
                }
                let is_256 = sym.ends_with("256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let enc = 0x44i64 | (2i64 << 8) | (1i64 << 12) | ((imm & 0xFF) << 16) | ymm3;
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I64 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse.movmsk.ps" | "llvm.x86.avx.movmsk.ps.256"
            | "llvm.x86.sse2.movmsk.pd" | "llvm.x86.avx.movmsk.pd.256" => {
                let kind = if sym.contains(".pd") { 2i64 } else { 1i64 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let mask = unsafe { (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, kind, a) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(mask, FtlcTy::I32));
                true
            }
            "llvm.x86.sse.min.ps" | "llvm.x86.avx.min.ps.256"
            | "llvm.x86.sse.max.ps" | "llvm.x86.avx.max.ps.256"
            | "llvm.x86.sse2.min.pd" | "llvm.x86.avx.min.pd.256"
            | "llvm.x86.sse2.max.pd" | "llvm.x86.avx.max.pd.256" => {
                let is_min = sym.contains(".min.");
                let is_pd = sym.contains(".pd");
                let is_256 = sym.contains("256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if is_pd { FtlcTy::F64 } else { FtlcTy::F32 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let pfx = if is_pd { 0i64 } else { 3i64 << 10 };
                let ymm3 = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let opc = if is_min { 0x5Di64 } else { 0x5Fi64 };
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, opc | pfx | ymm3, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse.sqrt.ps" | "llvm.x86.avx.sqrt.ps.256"
            | "llvm.x86.sse2.sqrt.pd" | "llvm.x86.avx.sqrt.pd.256"
            | "llvm.x86.sse.rcp.ps" | "llvm.x86.avx.rcp.ps.256"
            | "llvm.x86.sse.rsqrt.ps" | "llvm.x86.avx.rsqrt.ps.256" => {
                let is_pd = sym.contains(".pd");
                let is_256 = sym.contains("256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if is_pd { FtlcTy::F64 } else { FtlcTy::F32 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let pfx = if is_pd { 0i64 } else { 3i64 << 10 };
                let ymm = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) } else { 0 };
                let opc = if sym.contains("rsqrt") { 0x52i64 } else if sym.contains("rcp") { 0x53i64 } else { 0x51i64 };
                let enc = opc | pfx | (1i64 << 14) | ymm;
                let ops = [a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 1)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse41.round.ps" | "llvm.x86.avx.round.ps.256"
            | "llvm.x86.sse41.round.pd" | "llvm.x86.avx.round.pd.256" => {
                let is_pd = sym.contains(".pd");
                let is_256 = sym.contains("256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if is_pd { FtlcTy::F64 } else { FtlcTy::F32 };
                let imm = self.eval_const_int(&args[1].node).unwrap_or(0) as i64;
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let opc = if is_pd { 0x09i64 } else { 0x08i64 }; // 66 0F 3A 08/09 (vroundps/vroundpd)
                let ymm = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) } else { 0 };
                let enc = opc | (2i64 << 8) | (1i64 << 12) | (1i64 << 14) | ((imm & 0xFF) << 16) | ymm;
                let ops = [a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 1)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.cvttps2dq" | "llvm.x86.avx.cvtt.ps2dq.256"
            | "llvm.x86.sse2.cvtps2dq" | "llvm.x86.avx.cvt.ps2dq.256" => {
                let is_trunc = sym.contains("cvtt");
                let is_256 = sym.contains("256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let pfx = if is_trunc { 2i64 << 10 } else { 0i64 }; // 2=F3 (vcvttps2dq), 0=66 (vcvtps2dq)
                let ymm = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) } else { 0 };
                let enc = 0x5Bi64 | pfx | (1i64 << 14) | ymm;
                let ops = [a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, enc, ops.as_ptr(), 1)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse41.pblendvb" | "llvm.x86.avx2.pblendvb"
            | "llvm.x86.sse41.blendvps" | "llvm.x86.avx.blendv.ps.256"
            | "llvm.x86.sse41.blendvpd" | "llvm.x86.avx.blendv.pd.256" => {
                let is_256 = sym.contains("256") || sym.contains("avx2");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                if self.cx.has_avx2 {
                    let (av, al) = self.lower_operand(&args[0].node);
                    let (bv, bl) = self.lower_operand(&args[1].node);
                    let (mv, ml) = self.lower_operand(&args[2].node);
                    let (a, _) = self.val_as_vec(av, al);
                    let (b, _) = self.val_as_vec(bv, bl);
                    let (m, _) = self.val_as_vec(mv, ml);
                    let (opc, et) = if sym.contains("blendv.pd") || sym.contains("blendvpd") {
                        (0x4Bi64, FtlcTy::F64)
                    } else if sym.contains("blendv.ps") || sym.contains("blendvps") {
                        (0x4Ai64, FtlcTy::F32)
                    } else {
                        (0x4Ci64, FtlcTy::I8)
                    };
                    let ymm3 = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                    let enc = opc | (2i64 << 8) | (1i64 << 33) | (1i64 << 34) | ymm3; // VEX.66.0F3A 4A/4B/4C /r /is4
                    let ops = [a, b, m];
                    let res = unsafe {
                        (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 3)
                    };
                    self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                    return true;
                }
                let (et, mt, esz) = if sym.contains("blendv.pd") || sym.contains("blendvpd") {
                    (FtlcTy::F64, FtlcTy::I64, 8i64)
                } else if sym.contains("blendv.ps") || sym.contains("blendvps") {
                    (FtlcTy::F32, FtlcTy::I32, 4i64)
                } else {
                    (FtlcTy::I8, FtlcTy::I8, 1i64)
                };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (mv, ml) = self.lower_operand(&args[2].node);
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let mp = self.val_as_ptr(mv, ml);
                let n = (al.size.bytes() as i64) / esz;
                let c0 = self.emit_const(if esz == 1 { FtlcTy::I32 } else { mt }, 0);
                for i in 0..n {
                    let a = self.emit_load(et, et, false, self.emit_ptr_add(ap, i * esz), esz as u32);
                    let b = self.emit_load(et, et, false, self.emit_ptr_add(bp, i * esz), esz as u32);
                    let m = if esz == 1 {
                        self.emit_load(FtlcTy::I32, FtlcTy::I8, true, self.emit_ptr_add(mp, i), 1)
                    } else {
                        self.emit_load(mt, mt, true, self.emit_ptr_add(mp, i * esz), esz as u32)
                    };
                    let neg = self.emit_binop(BinOp::Slt, FtlcTy::I32, m, c0);
                    let r = unsafe { (self.api.emit_select)(self.ftlc_fn, self.cur_bb, et as u8, neg, b, a) };
                    self.emit_store(et, self.emit_ptr_add(dst.ptr, i * esz), r, esz as u32);
                }
                true
            }
            "llvm.x86.sse.cmp.ps" | "llvm.x86.avx.cmp.ps.256"
            | "llvm.x86.sse2.cmp.pd" | "llvm.x86.avx.cmp.pd.256" => {
                let is_pd = sym.contains(".pd");
                let is_256 = sym.contains("256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if is_pd { FtlcTy::F64 } else { FtlcTy::F32 };
                let imm = self.eval_const_int(&args[2].node).unwrap_or(0) as i64;
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let pfx = if is_pd { 0i64 } else { 3i64 << 10 };
                let ymm3 = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let enc = 0xC2i64 | pfx | (1i64 << 12) | ((imm & 0xFF) << 16) | ymm3;
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.psll.w" | "llvm.x86.avx2.psll.w"
            | "llvm.x86.sse2.psrl.w" | "llvm.x86.avx2.psrl.w"
            | "llvm.x86.sse2.psra.w" | "llvm.x86.avx2.psra.w"
            | "llvm.x86.sse2.psll.d" | "llvm.x86.avx2.psll.d"
            | "llvm.x86.sse2.psrl.d" | "llvm.x86.avx2.psrl.d"
            | "llvm.x86.sse2.psra.d" | "llvm.x86.avx2.psra.d"
            | "llvm.x86.sse2.psll.q" | "llvm.x86.avx2.psll.q"
            | "llvm.x86.sse2.psrl.q" | "llvm.x86.avx2.psrl.q" => {
                let vty = if sym.contains("avx2") { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if sym.ends_with(".w") { FtlcTy::I16 } else if sym.ends_with(".d") { FtlcTy::I32 } else { FtlcTy::I64 };
                let bop = if sym.contains("psll") { BinOp::Shl } else if sym.contains("psra") { BinOp::Sar } else { BinOp::Shr };
                let (av, al) = self.lower_operand(&args[0].node);
                let (sv, sl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let sp = self.val_as_ptr(sv, sl);
                let sh64 = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, sp, 8);
                let sh = self.coerce_int(sh64, FtlcTy::I64, FtlcTy::I32, false);
                let res = unsafe {
                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, et as u8, a, sh)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.pslli.w" | "llvm.x86.avx2.pslli.w"
            | "llvm.x86.sse2.psrli.w" | "llvm.x86.avx2.psrli.w"
            | "llvm.x86.sse2.psrai.w" | "llvm.x86.avx2.psrai.w"
            | "llvm.x86.sse2.pslli.d" | "llvm.x86.avx2.pslli.d"
            | "llvm.x86.sse2.psrli.d" | "llvm.x86.avx2.psrli.d"
            | "llvm.x86.sse2.psrai.d" | "llvm.x86.avx2.psrai.d"
            | "llvm.x86.sse2.pslli.q" | "llvm.x86.avx2.pslli.q"
            | "llvm.x86.sse2.psrli.q" | "llvm.x86.avx2.psrli.q" => {
                let vty = if sym.contains("avx2") { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if sym.ends_with(".w") { FtlcTy::I16 } else if sym.ends_with(".d") { FtlcTy::I32 } else { FtlcTy::I64 };
                let bop = if sym.contains("pslli") { BinOp::Shl } else if sym.contains("psrai") { BinOp::Sar } else { BinOp::Shr };
                let (av, al) = self.lower_operand(&args[0].node);
                let (sv, sl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (si, st) = self.val_as_scalar(sv, sl);
                let sh = self.coerce_int(si, st, FtlcTy::I32, false);
                let res = unsafe {
                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, bop as u8, vty as u8, et as u8, a, sh)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.xgetbv" => {
                // Report OS XCR0 state matching target ISA (X87+SSE+AVX = 0x7 on x86-64-v3, X87 = 0x1 baseline)
                let xcr0 = if self.cx.has_avx2 { 0x7i64 } else { 0x1i64 };
                let v = self.emit_const(FtlcTy::I64, xcr0);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(v, FtlcTy::I64));
                true
            }
            s if s.starts_with("llvm.prefetch") || s == "llvm.x86.avx.vzeroupper" => true,
            "llvm.x86.sse2.pavg.b" | "llvm.x86.avx2.pavg.b"
            | "llvm.x86.sse2.pavg.w" | "llvm.x86.avx2.pavg.w" => {
                let is_avx2 = sym.contains("avx2");
                let vty = if is_avx2 { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if sym.ends_with(".w") { FtlcTy::I16 } else { FtlcTy::I8 };
                let opc = if sym.ends_with(".w") { 0xE3i64 } else { 0xE0i64 };
                let ymm3 = if is_avx2 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, opc | ymm3, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.subborrow.32" | "llvm.x86.subborrow.64"
            | "llvm.x86.addcarry.32" | "llvm.x86.addcarry.64" => {
                let is_sub = sym.contains("subborrow");
                let wty = if sym.ends_with(".32") { FtlcTy::I32 } else { FtlcTy::I64 };
                let wsz = ty_byte_size(wty);
                let (cv, cl) = self.lower_operand(&args[0].node);
                let (av, al) = self.lower_operand(&args[1].node);
                let (bv, bl) = self.lower_operand(&args[2].node);
                let (ci, ct) = self.val_as_scalar(cv, cl);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                let c32 = self.coerce_int(ci, ct, FtlcTy::I32, false);
                let c_in32 = self.emit_binop(BinOp::Ne, FtlcTy::I32, c32, self.emit_const(FtlcTy::I32, 0));
                let c_in = self.coerce_int(c_in32, FtlcTy::I32, wty, false);
                let a = self.coerce_int(ai, at, wty, false);
                let b = self.coerce_int(bi, bt, wty, false);
                let (out_val, c_out32) = if is_sub {
                    let d1 = self.emit_binop(BinOp::Sub, wty, a, b);
                    let b1 = self.emit_binop(BinOp::Ult, FtlcTy::I32, a, b);
                    let d2 = self.emit_binop(BinOp::Sub, wty, d1, c_in);
                    let b2 = self.emit_binop(BinOp::Ult, FtlcTy::I32, d1, c_in);
                    (d2, self.emit_binop(BinOp::Or, FtlcTy::I32, b1, b2))
                } else {
                    let s1 = self.emit_binop(BinOp::Add, wty, a, b);
                    let c1 = self.emit_binop(BinOp::Ult, FtlcTy::I32, s1, a);
                    let s2 = self.emit_binop(BinOp::Add, wty, s1, c_in);
                    let c2 = self.emit_binop(BinOp::Ult, FtlcTy::I32, s2, s1);
                    (s2, self.emit_binop(BinOp::Or, FtlcTy::I32, c1, c2))
                };
                let c_out8 = self.coerce_int(c_out32, FtlcTy::I32, FtlcTy::I8, false);
                // Always use field offsets because rustc may reorder `(u8, u64)` tuple layout.
                let off0 = dst.layout.fields.offset(0).bytes() as i64;
                let off1 = dst.layout.fields.offset(1).bytes() as i64;
                self.emit_store(FtlcTy::I8, self.emit_ptr_add(dst.ptr, off0), c_out8, 1);
                self.emit_store(wty, self.emit_ptr_add(dst.ptr, off1), out_val, wsz);
                true
            }
            "llvm.x86.sha256rnds2" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (kv, kl) = self.lower_operand(&args[2].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let (k, _) = self.val_as_vec(kv, kl);
                let enc = 0xCBi64 | (1i64 << 8) | 3072 | (1i64 << 36) | (1i64 << 35);
                let ops = [a, b, k];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, enc, ops.as_ptr(), 3)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sha256msg1" | "llvm.x86.sha256msg2"
            | "llvm.x86.sha1nexte" | "llvm.x86.sha1msg1" | "llvm.x86.sha1msg2" => {
                let opc = match sym {
                    "llvm.x86.sha256msg1" => 0xCCi64,
                    "llvm.x86.sha256msg2" => 0xCDi64,
                    "llvm.x86.sha1nexte" => 0xC8i64,
                    "llvm.x86.sha1msg1" => 0xC9i64,
                    _ => 0xCAi64,
                };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let enc = opc | (1i64 << 8) | 3072 | (1i64 << 36);
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sha1rnds4" => {
                let imm = self.eval_const_int(&args[2].node).unwrap_or(0) as i64;
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let enc = 0xCCi64 | (2i64 << 8) | 3072 | (1i64 << 36) | (1i64 << 12) | ((imm & 0xFF) << 16);
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I32 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.avx2.psrlv.d" | "llvm.x86.avx2.psrlv.d.256"
            | "llvm.x86.avx2.psrlv.q" | "llvm.x86.avx2.psrlv.q.256"
            | "llvm.x86.avx2.psllv.d" | "llvm.x86.avx2.psllv.d.256"
            | "llvm.x86.avx2.psllv.q" | "llvm.x86.avx2.psllv.q.256"
            | "llvm.x86.avx2.psrav.d" | "llvm.x86.avx2.psrav.d.256" => {
                let is_256 = sym.ends_with(".256");
                let is_q = sym.contains(".q");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let et = if is_q { FtlcTy::I64 } else { FtlcTy::I32 };
                let opc = if sym.contains("psllv") { 0x47i64 } else if sym.contains("psrav") { 0x46i64 } else { 0x45i64 };
                let wbit = if is_q { 1i64 << 28 } else { 0 };
                let ymm3 = if is_256 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let enc = opc | (1i64 << 8) | wbit | (1i64 << 33) | ymm3;
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, et as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.rdtsc" => {
                let ts = unsafe { (self.api.emit_rdtsc)(self.ftlc_fn, self.cur_bb) };
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(ts, FtlcTy::I64));
                true
            }
            "llvm.x86.sse42.crc32.32.8" | "llvm.x86.sse42.crc32.32.16"
            | "llvm.x86.sse42.crc32.32.32" | "llvm.x86.sse42.crc32.64.64" => {
                let width = if sym.ends_with(".8") { 1i64 } else if sym.ends_with(".16") { 2 } else if sym.ends_with(".32") { 4 } else { 8 };
                let enc = width << 4;
                let (cv, cl) = self.lower_operand(&args[0].node);
                let (vv, vl) = self.lower_operand(&args[1].node);
                let (ci, ct) = self.val_as_scalar(cv, cl);
                let (vi, vt) = self.val_as_scalar(vv, vl);
                let c64 = self.coerce_int(ci, ct, FtlcTy::I64, false);
                let v64 = self.coerce_int(vi, vt, FtlcTy::I64, false);
                let r64 = unsafe { (self.api.emit_gop)(self.ftlc_fn, self.cur_bb, enc, c64, v64) };
                let dt = abi::layout_scalar_ty(dst.layout).unwrap_or(if width == 8 { FtlcTy::I64 } else { FtlcTy::I32 });
                let r = self.coerce_int(r64, FtlcTy::I64, dt, false);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(r, dt));
                true
            }
            "llvm.x86.avx512.pternlog.d.128" | "llvm.x86.avx512.pternlog.d.256" | "llvm.x86.avx512.pternlog.d.512"
            | "llvm.x86.avx512.pternlog.q.128" | "llvm.x86.avx512.pternlog.q.256" | "llvm.x86.avx512.pternlog.q.512" => {
                let imm = (self.eval_const_int(&args[3].node).unwrap_or(0) & 0xFF) as u8;
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (cv, cl) = self.lower_operand(&args[2].node);
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let cp = self.val_as_ptr(cv, cl);
                let n_qwords = (al.size.bytes() / 8) as i64;
                // Pure bitwise truth-table IR (zero %zmm emitted).
                for q in 0..n_qwords {
                    let off = q * 8;
                    let a = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(ap, off), 8);
                    let b = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(bp, off), 8);
                    let c = self.emit_load(FtlcTy::I64, FtlcTy::I64, false, self.emit_ptr_add(cp, off), 8);
                    let na = self.emit_unop(UnOp::Not, FtlcTy::I64, a);
                    let nb = self.emit_unop(UnOp::Not, FtlcTy::I64, b);
                    let nc = self.emit_unop(UnOp::Not, FtlcTy::I64, c);
                    let mut acc: Option<*mut FtlcInst> = None;
                    for m in 0u8..8 {
                        if (imm >> m) & 1 != 0 {
                            let ta = if (m & 4) != 0 { a } else { na };
                            let tb = if (m & 2) != 0 { b } else { nb };
                            let tc = if (m & 1) != 0 { c } else { nc };
                            let ab = self.emit_binop(BinOp::And, FtlcTy::I64, ta, tb);
                            let term = self.emit_binop(BinOp::And, FtlcTy::I64, ab, tc);
                            acc = Some(match acc {
                                None => term,
                                Some(prev) => self.emit_binop(BinOp::Or, FtlcTy::I64, prev, term),
                            });
                        }
                    }
                    let res = acc.unwrap_or_else(|| self.emit_const(FtlcTy::I64, 0));
                    self.emit_store(FtlcTy::I64, self.emit_ptr_add(dst.ptr, off), res, 8);
                }
                true
            }
            "llvm.x86.vcvtph2ps.128" | "llvm.x86.vcvtph2ps.256" => {
                let is_256 = sym.ends_with(".256");
                let vty = if is_256 { FtlcTy::V256 } else { FtlcTy::V128 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let enc = 0x13i64 | (1i64 << 8) | (1i64 << 14) | (1i64 << 33)
                    | if is_256 { (1i64 << 15) | (1i64 << 29) } else { 0 };
                let ops = [a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::F32 as u8, enc, ops.as_ptr(), 1)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.vcvtps2ph.128" | "llvm.x86.vcvtps2ph.256" => {
                let is_256 = sym.ends_with(".256");
                let imm = self.eval_const_int(&args[1].node).unwrap_or(0) as i64;
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let enc = 0x1Di64 | (2i64 << 8) | (1i64 << 12) | ((imm & 0xFF) << 16)
                    | (1i64 << 14) | (1i64 << 32) | (1i64 << 33)
                    | if is_256 { (1i64 << 15) | (1i64 << 30) } else { 0 };
                let ops = [a, a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I16 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.ssse3.pmul.hr.sw.128" | "llvm.x86.avx2.pmul.hr.sw" => {
                let is_avx2 = sym.contains("avx2");
                let vty = if is_avx2 { FtlcTy::V256 } else { FtlcTy::V128 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = if is_avx2 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let enc = 0x0Bi64 | (1i64 << 8) | ymm3; // 66 0F 38 0B (pmulhrsw / vpmulhrsw)
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I16 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.ssse3.pmadd.ub.sw.128" | "llvm.x86.avx2.pmadd.ub.sw" => {
                let is_avx2 = sym.contains("avx2");
                let vty = if is_avx2 { FtlcTy::V256 } else { FtlcTy::V128 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = if is_avx2 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let enc = 0x04i64 | (1i64 << 8) | ymm3; // 66 0F 38 04 (pmaddubsw / vpmaddubsw)
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I16 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse2.pmadd.wd" | "llvm.x86.avx2.pmadd.wd" => {
                let is_avx2 = sym.contains("avx2");
                let vty = if is_avx2 { FtlcTy::V256 } else { FtlcTy::V128 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = if is_avx2 { (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) } else { 0 };
                let enc = 0xF5i64 | ymm3; // 66 0F F5 (pmaddwd / vpmaddwd)
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(vty, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.avx2.pmulhu.w" | "llvm.x86.avx2.pmulh.w" => {
                let signed = sym.ends_with("pmulh.w");
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31);
                let enc = (if signed { 0xE5i64 } else { 0xE4i64 }) | ymm3;
                let ops = [a, b];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, FtlcTy::I16 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V256, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.avx2.permd" | "llvm.x86.avx2.permps" => {
                let is_ps = sym.ends_with("permps");
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let ymm3 = (1i64 << 15) | (1i64 << 29) | (1i64 << 30) | (1i64 << 31) | (1i64 << 33);
                // VEX.256.66.0F38.W0 36 /r (vpermd) or 16 /r (vpermps): vvvv=idx(b), r/m=src(a)
                let op = if is_ps { 0x16i64 } else { 0x36i64 };
                let enc = op | (1i64 << 8) | ymm3;
                let lane_ty = if is_ps { FtlcTy::F32 } else { FtlcTy::I32 };
                let ops = [b, a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V256 as u8, lane_ty as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V256, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.avx2.psad.bw" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let res = unsafe {
                    (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, 255, FtlcTy::V256 as u8, FtlcTy::I8 as u8, a, b)
                };
                self.emit_store(FtlcTy::V256, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.sse41.ptestz" | "llvm.x86.sse41.ptestc" | "llvm.x86.avx.ptestz.256" | "llvm.x86.avx.ptestc.256" => {
                let is_c = sym.contains("ptestc");
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (b, _) = self.val_as_vec(bv, bl);
                let vty = if sym.contains("256") { FtlcTy::V256 } else { FtlcTy::V128 };
                let zero = unsafe { (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, self.emit_const(FtlcTy::I32, 0)) };
                let masked = if is_c {
                    let ones = unsafe { (self.api.emit_vsplat)(self.ftlc_fn, self.cur_bb, vty as u8, FtlcTy::I32 as u8, 0, self.emit_const(FtlcTy::I32, -1)) };
                    let not_a = unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Xor as u8, vty as u8, FtlcTy::I8 as u8, a, ones) };
                    unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::And as u8, vty as u8, FtlcTy::I8 as u8, not_a, b) }
                } else {
                    unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::And as u8, vty as u8, FtlcTy::I8 as u8, a, b) }
                };
                let eqz = unsafe { (self.api.emit_vbinop)(self.ftlc_fn, self.cur_bb, BinOp::Eq as u8, vty as u8, FtlcTy::I8 as u8, masked, zero) };
                let mask = unsafe { (self.api.emit_vtoint)(self.ftlc_fn, self.cur_bb, FtlcTy::I32 as u8, 0, eqz) };
                let full = if vty == FtlcTy::V256 { -1i64 } else { 0xFFFFi64 };
                let res = self.emit_binop(BinOp::Eq, FtlcTy::I32, mask, self.emit_const(FtlcTy::I32, full));
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, FtlcTy::I32));
                true
            }
            "llvm.x86.bmi.pdep.32" | "llvm.x86.bmi.pdep.64"
            | "llvm.x86.bmi.pext.32" | "llvm.x86.bmi.pext.64"
            | "llvm.x86.bmi.bzhi.32" | "llvm.x86.bmi.bzhi.64"
            | "llvm.x86.bmi.bextr.32" | "llvm.x86.bmi.bextr.64" => {
                let op_id = if sym.contains(".pdep.") {
                    1i64
                } else if sym.contains(".pext.") {
                    2i64
                } else if sym.contains(".bzhi.") {
                    3i64
                } else {
                    4i64
                };
                let is_64 = sym.ends_with(".64");
                let width = if is_64 { 8i64 } else { 4i64 };
                let dt = if is_64 { FtlcTy::I64 } else { FtlcTy::I32 };
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let (ai, at) = self.val_as_scalar(av, al);
                let (bi, bt) = self.val_as_scalar(bv, bl);
                let a64 = self.coerce_int(ai, at, FtlcTy::I64, false);
                let b64 = self.coerce_int(bi, bt, FtlcTy::I64, false);
                let r64 = unsafe {
                    (self.api.emit_gop)(self.ftlc_fn, self.cur_bb, op_id | (width << 4), a64, b64)
                };
                let res = self.coerce_int(r64, FtlcTy::I64, dt, false);
                self.store_val_to_ptr(dst.ptr, dst.layout, Val::Scalar(res, dt));
                true
            }
            "llvm.x86.avx512.pshuf.b.512" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (bv, bl) = self.lower_operand(&args[1].node);
                let ap = self.val_as_ptr(av, al);
                let bp = self.val_as_ptr(bv, bl);
                let enc = 0x00i64 | (1i64 << 8); // 66 0F 38 00 (pshufb)
                for chunk in 0..4i64 {
                    let a_c = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(ap, chunk * 16), 16);
                    let b_c = self.emit_load(FtlcTy::V128, FtlcTy::V128, false, self.emit_ptr_add(bp, chunk * 16), 16);
                    let ops = [a_c, b_c];
                    let res = unsafe {
                        (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                    };
                    self.emit_store(FtlcTy::V128, self.emit_ptr_add(dst.ptr, chunk * 16), res, 16);
                }
                true
            }
            "llvm.x86.avx512.permvar.di.512" | "llvm.x86.avx512.permvar.df.512"
            | "llvm.x86.avx512.permvar.di.256" | "llvm.x86.avx512.permvar.df.256"
            | "llvm.x86.avx512.permvar.si.512" | "llvm.x86.avx512.permvar.sf.512"
            | "llvm.x86.avx512.permvar.si.256" | "llvm.x86.avx512.permvar.sf.256" => {
                let is_64 = sym.contains(".di.") || sym.contains(".df.");
                let is_512 = sym.ends_with(".512");
                let lane_ty = if is_64 { FtlcTy::I64 } else { FtlcTy::I32 };
                let lane_bytes: i64 = if is_64 { 8 } else { 4 };
                let n: i64 = match (is_64, is_512) {
                    (true, true) => 8,
                    (true, false) => 4,
                    (false, true) => 16,
                    (false, false) => 8,
                };
                let (av, al) = self.lower_operand(&args[0].node);
                let (iv, il) = self.lower_operand(&args[1].node);
                let src_p = self.val_as_ptr(av, al);
                let idx_p = self.val_as_ptr(iv, il);
                let align = lane_bytes as u32;
                let mask_c = self.emit_const(FtlcTy::I64, n - 1);
                let sh_c = self.emit_const(FtlcTy::I64, if is_64 { 3 } else { 2 });
                for i in 0..n {
                    let raw_idx = self.emit_load(lane_ty, lane_ty, false, self.emit_ptr_add(idx_p, i * lane_bytes), align);
                    let idx64 = self.coerce_int(raw_idx, lane_ty, FtlcTy::I64, false);
                    let masked = self.emit_binop(BinOp::And, FtlcTy::I64, idx64, mask_c);
                    let byte_off = self.emit_binop(BinOp::Shl, FtlcTy::I64, masked, sh_c);
                    let elem_p = self.emit_binop(BinOp::Add, FtlcTy::I64, src_p, byte_off);
                    let val = self.emit_load(lane_ty, lane_ty, false, elem_p, align);
                    self.emit_store(lane_ty, self.emit_ptr_add(dst.ptr, i * lane_bytes), val, align);
                }
                true
            }
            "llvm.x86.aesni.aesenc" | "llvm.x86.aesni.aesenclast"
            | "llvm.x86.aesni.aesdec" | "llvm.x86.aesni.aesdeclast" => {
                let op = if sym.ends_with(".aesenc") {
                    0xDCi64
                } else if sym.ends_with(".aesenclast") {
                    0xDDi64
                } else if sym.ends_with(".aesdec") {
                    0xDEi64
                } else {
                    0xDFi64
                };
                let (av, al) = self.lower_operand(&args[0].node);
                let (kv, kl) = self.lower_operand(&args[1].node);
                let (a, _) = self.val_as_vec(av, al);
                let (k, _) = self.val_as_vec(kv, kl);
                let enc = op | (1i64 << 8); // E38(op)
                let ops = [a, k];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.aesni.aesimc" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let enc = 0xDBi64 | (1i64 << 8) | (1i64 << 14); // E38(0xDB) | EUN
                let ops = [a, a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.aesni.aeskeygenassist" => {
                let (av, al) = self.lower_operand(&args[0].node);
                let (a, _) = self.val_as_vec(av, al);
                let imm = self.eval_const_int(&args[1].node).unwrap_or(0) as i64;
                // E3A(0xDF) | EUN | EIMM(imm)
                let enc = 0xDFi64 | (2i64 << 8) | (1i64 << 14) | (1i64 << 12) | ((imm & 0xFF) << 16);
                let ops = [a, a];
                let res = unsafe {
                    (self.api.emit_vop)(self.ftlc_fn, self.cur_bb, FtlcTy::V128 as u8, FtlcTy::I8 as u8, enc, ops.as_ptr(), 2)
                };
                self.emit_store(FtlcTy::V128, dst.ptr, res, dst.layout.align.bytes().max(1) as u32);
                true
            }
            "llvm.x86.rdtscp" => {
                unsafe {
                    (self.api.emit_atomic)(
                        self.ftlc_fn,
                        self.cur_bb,
                        AtomicOp::Fence as u8,
                        0,
                        FtlcTy::None as u8,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                }
                let ts = unsafe { (self.api.emit_rdtsc)(self.ftlc_fn, self.cur_bb) };
                let aux = self.emit_const(FtlcTy::I32, 0);
                let off0 = dst.layout.fields.offset(0).bytes() as i64;
                let off1 = dst.layout.fields.offset(1).bytes() as i64;
                self.emit_store(FtlcTy::I64, self.emit_ptr_add(dst.ptr, off0), ts, 8);
                self.emit_store(FtlcTy::I32, self.emit_ptr_add(dst.ptr, off1), aux, 4);
                true
            }
            _ => false,
        }
    }
}
