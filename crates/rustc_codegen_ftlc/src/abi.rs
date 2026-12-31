use ftlc_sys::Ty as FtlcTy;
use rustc_abi::{BackendRepr, Primitive, Reg, RegKind, Scalar, Signedness, Size, TargetDataLayout};
use rustc_middle::ty::layout::TyAndLayout;
use rustc_target::callconv::{ArgAttribute, CastTarget, FnAbi, IndirectMode, PassMode};

pub fn scalar_is_i128(s: Scalar) -> bool {
    matches!(s.primitive(), Primitive::Int(int, _) if int.size().bytes() == 16)
}

pub fn is_register_scalar_pair(a: Scalar, b: Scalar) -> bool {
    !scalar_is_i128(a) && !scalar_is_i128(b)
}

pub fn layout_is_i128<'tcx>(layout: TyAndLayout<'tcx>) -> bool {
    matches!(layout.backend_repr, BackendRepr::Scalar(s) if scalar_is_i128(s))
}

#[allow(dead_code)]
pub fn layout_is_simd<'tcx>(layout: TyAndLayout<'tcx>) -> bool {
    matches!(layout.backend_repr, BackendRepr::SimdVector { .. })
}

pub fn simd_ftlc_ty(size: Size, allow_v256: bool) -> Option<FtlcTy> {
    match size.bytes() {
        1 => Some(FtlcTy::I8),
        2 => Some(FtlcTy::I16),
        4 => Some(FtlcTy::I32),
        8 => Some(FtlcTy::I64),
        16 => Some(FtlcTy::V128),
        32 if allow_v256 => Some(FtlcTy::V256),
        _ => None,
    }
}

pub fn simd_abi_ftlc_ty(size: Size, is_aarch64: bool) -> Option<FtlcTy> {
    match size.bytes() {
        1 => Some(FtlcTy::I8),
        2 => Some(FtlcTy::I16),
        4 => Some(FtlcTy::I32),
        8 => Some(if is_aarch64 { FtlcTy::F64 } else { FtlcTy::I64 }),
        16 => Some(FtlcTy::V128),
        32 if !is_aarch64 => Some(FtlcTy::V256),
        _ => None,
    }
}

pub fn scalar_to_ftlc_ty(s: Scalar) -> FtlcTy {
    match s.primitive() {
        Primitive::Bool => FtlcTy::I8,
        Primitive::Int(int, _) => match int.size().bytes() {
            1 => FtlcTy::I8,
            2 => FtlcTy::I16,
            4 => FtlcTy::I32,
            8 => FtlcTy::I64,
            16 => FtlcTy::I64, // 128-bit scalars are split into Pair(I64, I64) at call/value boundaries
            other => panic!("unsupported scalar int size {other} bytes in FTLC backend"),
        },
        Primitive::Float(f) => match f {
            rustc_abi::Float::F16 => FtlcTy::I16,
            rustc_abi::Float::F32 => FtlcTy::F32,
            rustc_abi::Float::F64 => FtlcTy::F64,
            other => panic!("unsupported float type {other:?} in FTLC backend"),
        },
        Primitive::Pointer(_) => FtlcTy::I64,
    }
}

pub fn scalar_is_signed(s: Scalar) -> bool {
    matches!(s.primitive(), Primitive::Int(_, Signedness::Signed))
}

pub fn is_float_ty(t: FtlcTy) -> bool {
    matches!(t, FtlcTy::F32 | FtlcTy::F64)
}

pub fn is_hfa_or_hva_ty(t: FtlcTy) -> bool {
    matches!(t, FtlcTy::F32 | FtlcTy::F64 | FtlcTy::V128)
}

pub fn layout_scalar_ty<'tcx>(layout: TyAndLayout<'tcx>) -> Option<FtlcTy> {
    match layout.backend_repr {
        BackendRepr::Scalar(s) if !scalar_is_i128(s) => Some(scalar_to_ftlc_ty(s)),
        BackendRepr::SimdVector { .. } => simd_ftlc_ty(layout.size, false),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub enum RetAbi {
    Void,
    Direct(FtlcTy),
    Pair(FtlcTy, FtlcTy),
    Multi([FtlcTy; 4], u8),
    Indirect,
}

#[derive(Clone, Debug)]
pub enum ArgAbiKind {
    Ignore,
    Direct(FtlcTy),
    Pair(FtlcTy, FtlcTy),
    Multi([FtlcTy; 4], u8),
    WidePair { a_is_128: bool, ta: FtlcTy, b_is_128: bool, tb: FtlcTy, b_offset: u64 },
    Indirect { size: u64, align: u32 },
    ByVal { size: u64, align: u32, qwords: usize },
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ParamAliasAttr {
    pub noalias: bool,
    pub nonnull: bool,
    pub deref_bytes: u32,
    pub on_stack: bool,
    pub align_even: bool,
    pub sext_narrow: bool,
}

#[derive(Clone, Debug)]
pub struct LoweredFnAbi {
    pub ret: RetAbi,
    pub ret_ftlc_ty: FtlcTy,
    pub has_sret: bool,
    pub sret_in_x8: bool,
    pub sret_size: u32,
    pub args: Vec<ArgAbiKind>,
    pub ftlc_params: Vec<FtlcTy>,
    pub param_attrs: Vec<ParamAliasAttr>,
}

fn reg_to_ftlc_ty(r: Reg) -> FtlcTy {
    match r.kind {
        RegKind::Float => match r.size.bytes() {
            4 => FtlcTy::F32,
            8 => FtlcTy::F64,
            16 => FtlcTy::V128,
            _ => FtlcTy::F64,
        },
        RegKind::Vector { .. } => match r.size.bytes() {
            16 => FtlcTy::V128,
            32 => FtlcTy::V256,
            8 => FtlcTy::F64,
            _ => int_ty_for_size(r.size),
        },
        _ => int_ty_for_size(r.size),
    }
}

fn cast_target_regs(dl: &TargetDataLayout, cast: &CastTarget, is_aarch64: bool) -> Vec<(FtlcTy, bool)> {
    let mut regs = Vec::new();
    let push_reg = |regs: &mut Vec<(FtlcTy, bool)>, r: Reg| {
        if r.kind == RegKind::Integer && r.size.bytes() == 16 {
            regs.push((FtlcTy::I64, is_aarch64));
            regs.push((FtlcTy::I64, false));
        } else {
            regs.push((reg_to_ftlc_ty(r), false));
        }
    };
    for &r in &cast.prefix {
        if r.size.bytes() > 0 {
            push_reg(&mut regs, r);
        }
    }
    let unit_sz = cast.rest.unit.size.bytes();
    let total_rest = cast.rest.total.bytes();
    if unit_sz > 0 && total_rest > 0 {
        // On x86-64 SysV, `Uniform { unit: f32, total: 8|16 }` packs two f32s per 8-byte XMM eightbyte.
        // On AArch64 (AAPCS64/Darwin), HFAs pass & return in individual s0..s3 / d0..d3 registers!
        let step_sz = if !is_aarch64 && cast.rest.unit.kind == RegKind::Float && unit_sz == 4 && total_rest >= 8 {
            8
        } else {
            unit_sz
        };
        let mut rem = total_rest;
        while rem > 0 {
            let chunk = rem.min(step_sz);
            let r = Reg { kind: cast.rest.unit.kind, size: Size::from_bytes(chunk) };
            push_reg(&mut regs, r);
            rem -= chunk;
        }
    }
    if regs.is_empty() {
        let sz = cast.size(dl).bytes();
        if sz > 0 && sz <= 8 {
            regs.push((int_ty_for_size(Size::from_bytes(sz)), false));
        } else if sz > 8 && sz <= 16 {
            regs.push((FtlcTy::I64, false));
            regs.push((int_ty_for_size(Size::from_bytes(sz - 8)), false));
        }
    }
    regs
}

pub fn lower_fn_abi<'tcx, T>(
    dl: &TargetDataLayout,
    fn_abi: &FnAbi<'tcx, T>,
    is_aarch64: bool,
    is_macos: bool,
) -> LoweredFnAbi {
    let mut ftlc_params = Vec::new();
    let mut param_attrs = Vec::new();
    let mut sret_size = 0u32;
    let align_i128_even = is_aarch64;
    let darwin_varargs = fn_abi.c_variadic && is_aarch64 && is_macos;
    let fixed_count = fn_abi.fixed_count as usize;
    let mut fpr_used: usize = 0;
    let push_sret = |ftlc_params: &mut Vec<FtlcTy>, param_attrs: &mut Vec<ParamAliasAttr>, sz: u32| {
        ftlc_params.push(FtlcTy::I64);
        param_attrs.push(ParamAliasAttr {
            noalias: true,
            nonnull: true,
            deref_bytes: sz,
            on_stack: false,
            align_even: false,
            sext_narrow: false,
        });
    };
    let (ret, ret_ftlc_ty, has_sret) = match &fn_abi.ret.mode {
        PassMode::Ignore => (RetAbi::Void, FtlcTy::None, false),
        PassMode::Direct(_) => match fn_abi.ret.layout.backend_repr {
            BackendRepr::Scalar(s) if scalar_is_i128(s) => {
                (RetAbi::Pair(FtlcTy::I64, FtlcTy::I64), FtlcTy::I64, false)
            }
            BackendRepr::Scalar(s) => {
                let t = scalar_to_ftlc_ty(s);
                (RetAbi::Direct(t), t, false)
            }
            BackendRepr::SimdVector { .. } => {
                if let Some(t) = simd_abi_ftlc_ty(fn_abi.ret.layout.size, is_aarch64) {
                    (RetAbi::Direct(t), t, false)
                } else {
                    sret_size = fn_abi.ret.layout.size.bytes().min(u32::MAX as u64) as u32;
                    push_sret(&mut ftlc_params, &mut param_attrs, sret_size);
                    (RetAbi::Indirect, FtlcTy::None, true)
                }
            }
            _ => {
                let t = int_ty_for_size(fn_abi.ret.layout.size);
                (RetAbi::Direct(t), t, false)
            }
        },
        PassMode::Pair(_, _) => match fn_abi.ret.layout.backend_repr {
            BackendRepr::ScalarPair { a, b, .. } if !is_register_scalar_pair(a, b) => {
                sret_size = fn_abi.ret.layout.size.bytes().min(u32::MAX as u64) as u32;
                push_sret(&mut ftlc_params, &mut param_attrs, sret_size);
                (RetAbi::Indirect, FtlcTy::None, true)
            }
            BackendRepr::ScalarPair { a, b, .. } => {
                let ta = scalar_to_ftlc_ty(a);
                let tb = scalar_to_ftlc_ty(b);
                (RetAbi::Pair(ta, tb), ta, false)
            }
            _ => (RetAbi::Pair(FtlcTy::I64, FtlcTy::I64), FtlcTy::I64, false),
        },
        PassMode::Cast { cast, .. } => {
            let regs = cast_target_regs(dl, cast, is_aarch64);
            match regs.as_slice() {
                [] => (RetAbi::Void, FtlcTy::None, false),
                [(t, _)] => (RetAbi::Direct(*t), *t, false),
                [(ta, _), (tb, _)] => (RetAbi::Pair(*ta, *tb), *ta, false),
                [(t0, _), (t1, _), (t2, _)] if is_aarch64 && regs.iter().all(|&(t, _)| is_hfa_or_hva_ty(t)) => {
                    (RetAbi::Multi([*t0, *t1, *t2, FtlcTy::None], 3), *t0, false)
                }
                [(t0, _), (t1, _), (t2, _), (t3, _)] if is_aarch64 && regs.iter().all(|&(t, _)| is_hfa_or_hva_ty(t)) => {
                    (RetAbi::Multi([*t0, *t1, *t2, *t3], 4), *t0, false)
                }
                _ => {
                    sret_size = fn_abi.ret.layout.size.bytes().min(u32::MAX as u64) as u32;
                    push_sret(&mut ftlc_params, &mut param_attrs, sret_size);
                    (RetAbi::Indirect, FtlcTy::None, true)
                }
            }
        }
        PassMode::Indirect { .. } | PassMode::IndirectUnsized { .. } => {
            sret_size = fn_abi.ret.layout.size.bytes().min(u32::MAX as u64) as u32;
            push_sret(&mut ftlc_params, &mut param_attrs, sret_size);
            (RetAbi::Indirect, FtlcTy::None, true)
        }
    };

    let attr_for_ptr = |attrs: &rustc_target::callconv::ArgAttributes, ty: FtlcTy| -> ParamAliasAttr {
        if ty != FtlcTy::I64 {
            return ParamAliasAttr::default();
        }
        let non_null = attrs.regular.contains(ArgAttribute::NonNull);
        ParamAliasAttr {
            noalias: attrs.regular.contains(ArgAttribute::NoAlias),
            nonnull: non_null,
            deref_bytes: if non_null {
                attrs.pointee_size.bytes().min(u32::MAX as u64) as u32
            } else {
                0
            },
            on_stack: false,
            align_even: false,
            sext_narrow: false,
        }
    };

    let mut args = Vec::with_capacity(fn_abi.args.len());
    for (arg_idx, arg) in fn_abi.args.iter().enumerate() {
        let force_stack = darwin_varargs && arg_idx >= fixed_count;
        match &arg.mode {
            PassMode::Ignore => args.push(ArgAbiKind::Ignore),
            PassMode::Direct(attrs) => match arg.layout.backend_repr {
                BackendRepr::Scalar(s) if scalar_is_i128(s) => {
                    ftlc_params.push(FtlcTy::I64);
                    ftlc_params.push(FtlcTy::I64);
                    param_attrs.push(ParamAliasAttr {
                        on_stack: force_stack,
                        align_even: align_i128_even && !force_stack,
                        ..ParamAliasAttr::default()
                    });
                    param_attrs.push(ParamAliasAttr {
                        on_stack: force_stack,
                        ..ParamAliasAttr::default()
                    });
                    args.push(ArgAbiKind::Pair(FtlcTy::I64, FtlcTy::I64));
                }
                BackendRepr::Scalar(s) => {
                    let t = scalar_to_ftlc_ty(s);
                    if !force_stack && is_hfa_or_hva_ty(t) {
                        fpr_used = (fpr_used + 1).min(8);
                    }
                    let is_ptr = matches!(s.primitive(), rustc_abi::Primitive::Pointer(_));
                    ftlc_params.push(t);
                    let mut pa = if is_ptr { attr_for_ptr(attrs, t) } else { ParamAliasAttr::default() };
                    pa.on_stack |= force_stack;
                    pa.sext_narrow = is_aarch64
                        && is_macos
                        && matches!(t, FtlcTy::I8 | FtlcTy::I16)
                        && matches!(attrs.arg_ext, Some(ext) if ext.signedness == Signedness::Signed);
                    param_attrs.push(pa);
                    args.push(ArgAbiKind::Direct(t));
                }
                BackendRepr::SimdVector { .. } => {
                    if let Some(t) = simd_abi_ftlc_ty(arg.layout.size, is_aarch64) {
                        if !force_stack && is_hfa_or_hva_ty(t) {
                            fpr_used = (fpr_used + 1).min(8);
                        }
                        ftlc_params.push(t);
                        param_attrs.push(ParamAliasAttr { on_stack: force_stack, ..ParamAliasAttr::default() });
                        args.push(ArgAbiKind::Direct(t));
                    } else {
                        ftlc_params.push(FtlcTy::I64);
                        param_attrs.push(ParamAliasAttr {
                            noalias: attrs.regular.contains(ArgAttribute::NoAlias),
                            nonnull: attrs.regular.contains(ArgAttribute::NonNull) || arg.layout.size.bytes() > 0,
                            deref_bytes: arg.layout.size.bytes().min(u32::MAX as u64) as u32,
                            on_stack: force_stack,
                            align_even: false,
                            sext_narrow: false,
                        });
                        args.push(ArgAbiKind::Indirect {
                            size: arg.layout.size.bytes(),
                            align: arg.layout.align.bytes().max(1) as u32,
                        });
                    }
                }
                _ => {
                    let t = int_ty_for_size(arg.layout.size);
                    ftlc_params.push(t);
                    param_attrs.push(ParamAliasAttr { on_stack: force_stack, ..ParamAliasAttr::default() });
                    args.push(ArgAbiKind::Direct(t));
                }
            },
            PassMode::Pair(a_attrs, b_attrs) => {
                if let BackendRepr::ScalarPair { a, b, b_offset } = arg.layout.backend_repr {
                    if !is_register_scalar_pair(a, b) {
                        let a_is_128 = scalar_is_i128(a);
                        let b_is_128 = scalar_is_i128(b);
                        let ta = scalar_to_ftlc_ty(a);
                        let tb = scalar_to_ftlc_ty(b);
                        if a_is_128 {
                            ftlc_params.push(FtlcTy::I64);
                            ftlc_params.push(FtlcTy::I64);
                            param_attrs.push(ParamAliasAttr {
                                on_stack: force_stack,
                                align_even: align_i128_even && !force_stack,
                                ..ParamAliasAttr::default()
                            });
                            param_attrs.push(ParamAliasAttr { on_stack: force_stack, ..ParamAliasAttr::default() });
                        } else {
                            if !force_stack && is_hfa_or_hva_ty(ta) {
                                fpr_used = (fpr_used + 1).min(8);
                            }
                            let a_ptr = matches!(a.primitive(), rustc_abi::Primitive::Pointer(_));
                            ftlc_params.push(ta);
                            let mut pa = if a_ptr { attr_for_ptr(a_attrs, ta) } else { ParamAliasAttr::default() };
                            pa.on_stack |= force_stack;
                            param_attrs.push(pa);
                        }
                        if b_is_128 {
                            ftlc_params.push(FtlcTy::I64);
                            ftlc_params.push(FtlcTy::I64);
                            param_attrs.push(ParamAliasAttr {
                                on_stack: force_stack,
                                align_even: align_i128_even && !force_stack,
                                ..ParamAliasAttr::default()
                            });
                            param_attrs.push(ParamAliasAttr { on_stack: force_stack, ..ParamAliasAttr::default() });
                        } else {
                            if !force_stack && is_hfa_or_hva_ty(tb) {
                                fpr_used = (fpr_used + 1).min(8);
                            }
                            let b_ptr = matches!(b.primitive(), rustc_abi::Primitive::Pointer(_));
                            ftlc_params.push(tb);
                            let mut pa = if b_ptr { attr_for_ptr(b_attrs, tb) } else { ParamAliasAttr::default() };
                            pa.on_stack |= force_stack;
                            param_attrs.push(pa);
                        }
                        args.push(ArgAbiKind::WidePair {
                            a_is_128,
                            ta,
                            b_is_128,
                            tb,
                            b_offset: b_offset.bytes(),
                        });
                        continue;
                    }
                }
                let (ta, tb, a_ptr, b_ptr) = match arg.layout.backend_repr {
                    BackendRepr::ScalarPair { a, b, .. } => (
                        scalar_to_ftlc_ty(a),
                        scalar_to_ftlc_ty(b),
                        matches!(a.primitive(), rustc_abi::Primitive::Pointer(_)),
                        matches!(b.primitive(), rustc_abi::Primitive::Pointer(_)),
                    ),
                    _ => (FtlcTy::I64, FtlcTy::I64, false, false),
                };
                if !force_stack {
                    if is_hfa_or_hva_ty(ta) {
                        fpr_used = (fpr_used + 1).min(8);
                    }
                    if is_hfa_or_hva_ty(tb) {
                        fpr_used = (fpr_used + 1).min(8);
                    }
                }
                ftlc_params.push(ta);
                ftlc_params.push(tb);
                let mut pa = if a_ptr { attr_for_ptr(a_attrs, ta) } else { ParamAliasAttr::default() };
                pa.on_stack |= force_stack;
                param_attrs.push(pa);
                let mut pb = if b_ptr { attr_for_ptr(b_attrs, tb) } else { ParamAliasAttr::default() };
                pb.on_stack |= force_stack;
                param_attrs.push(pb);
                args.push(ArgAbiKind::Pair(ta, tb));
            }
            PassMode::Cast { cast, .. } => {
                let regs = cast_target_regs(dl, cast, is_aarch64);
                let is_hfa_hva = is_aarch64
                    && regs.len() >= 2
                    && regs.iter().all(|&(t, _)| is_hfa_or_hva_ty(t));
                let hfa_on_stack = if is_hfa_hva {
                    if force_stack || fpr_used + regs.len() > 8 {
                        if !force_stack {
                            fpr_used = 8;
                        }
                        true
                    } else {
                        fpr_used += regs.len();
                        false
                    }
                } else {
                    if !force_stack {
                        for &(t, _) in &regs {
                            if is_hfa_or_hva_ty(t) {
                                fpr_used = (fpr_used + 1).min(8);
                            }
                        }
                    }
                    force_stack
                };
                match regs.as_slice() {
                    [] => args.push(ArgAbiKind::Ignore),
                    [(t, ev)] => {
                        ftlc_params.push(*t);
                        param_attrs.push(ParamAliasAttr {
                            on_stack: force_stack,
                            align_even: *ev && !force_stack,
                            ..ParamAliasAttr::default()
                        });
                        args.push(ArgAbiKind::Direct(*t));
                    }
                    [(ta, eva), (tb, evb)] => {
                        ftlc_params.push(*ta);
                        ftlc_params.push(*tb);
                        param_attrs.push(ParamAliasAttr {
                            on_stack: hfa_on_stack,
                            align_even: *eva && !hfa_on_stack,
                            ..ParamAliasAttr::default()
                        });
                        param_attrs.push(ParamAliasAttr {
                            on_stack: hfa_on_stack,
                            align_even: *evb && !hfa_on_stack,
                            ..ParamAliasAttr::default()
                        });
                        args.push(ArgAbiKind::Pair(*ta, *tb));
                    }
                    [(t0, _), (t1, _), (t2, _)] if is_hfa_hva => {
                        for &t in &[*t0, *t1, *t2] {
                            ftlc_params.push(t);
                            param_attrs.push(ParamAliasAttr { on_stack: hfa_on_stack, ..ParamAliasAttr::default() });
                        }
                        args.push(ArgAbiKind::Multi([*t0, *t1, *t2, FtlcTy::None], 3));
                    }
                    [(t0, _), (t1, _), (t2, _), (t3, _)] if is_hfa_hva => {
                        for &t in &[*t0, *t1, *t2, *t3] {
                            ftlc_params.push(t);
                            param_attrs.push(ParamAliasAttr { on_stack: hfa_on_stack, ..ParamAliasAttr::default() });
                        }
                        args.push(ArgAbiKind::Multi([*t0, *t1, *t2, *t3], 4));
                    }
                    _ => {
                        ftlc_params.push(FtlcTy::I64);
                        param_attrs.push(ParamAliasAttr {
                            noalias: false,
                            nonnull: arg.layout.size.bytes() > 0,
                            deref_bytes: arg.layout.size.bytes().min(u32::MAX as u64) as u32,
                            on_stack: force_stack,
                            align_even: false,
                            sext_narrow: false,
                        });
                        args.push(ArgAbiKind::Indirect {
                            size: arg.layout.size.bytes(),
                            align: arg.layout.align.bytes().max(1) as u32,
                        });
                    }
                }
            }
            PassMode::Indirect { attrs, address_space: _, mode } => {
                let sz = arg.layout.size.bytes();
                let align = arg.layout.align.bytes().max(1) as u32;
                if matches!(mode, IndirectMode::OnStack) && sz > 0 {
                    let qwords = sz.div_ceil(8) as usize;
                    for _ in 0..qwords {
                        ftlc_params.push(FtlcTy::I64);
                        param_attrs.push(ParamAliasAttr {
                            noalias: false,
                            nonnull: false,
                            deref_bytes: 0,
                            on_stack: true,
                            align_even: false,
                            sext_narrow: false,
                        });
                    }
                    args.push(ArgAbiKind::ByVal { size: sz, align, qwords });
                } else {
                    ftlc_params.push(FtlcTy::I64);
                    param_attrs.push(ParamAliasAttr {
                        noalias: attrs.regular.contains(ArgAttribute::NoAlias),
                        nonnull: attrs.regular.contains(ArgAttribute::NonNull) || sz > 0,
                        deref_bytes: sz.min(u32::MAX as u64) as u32,
                        on_stack: force_stack,
                        align_even: false,
                        sext_narrow: false,
                    });
                    args.push(ArgAbiKind::Indirect { size: sz, align });
                }
            }
            PassMode::IndirectUnsized { .. } => {
                ftlc_params.push(FtlcTy::I64);
                param_attrs.push(ParamAliasAttr { on_stack: force_stack, ..ParamAliasAttr::default() });
                args.push(ArgAbiKind::Indirect {
                    size: arg.layout.size.bytes(),
                    align: arg.layout.align.bytes() as u32,
                });
            }
        }
    }

    debug_assert_eq!(param_attrs.len(), ftlc_params.len());
    LoweredFnAbi {
        ret,
        ret_ftlc_ty,
        has_sret,
        sret_in_x8: has_sret && is_aarch64,
        sret_size,
        args,
        ftlc_params,
        param_attrs,
    }
}

pub fn int_ty_for_size(size: Size) -> FtlcTy {
    match size.bytes() {
        0 => FtlcTy::None,
        1 => FtlcTy::I8,
        2 => FtlcTy::I16,
        3..=4 => FtlcTy::I32,
        _ => FtlcTy::I64,
    }
}
