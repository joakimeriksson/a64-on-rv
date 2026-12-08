//! A64 instruction decoder for the user-mode (EL0) integer subset the translator handles.
//!
//! `decode` turns one 32-bit instruction word into an [`Inst`]. Everything it does not know
//! becomes [`Inst::Undefined`], which the translator turns into a clean "unsupported
//! instruction" exit: an encoding is never executed as something it is not.
//!
//! Register operands are numbered 0..=30 for X0..X30, [`ZR`] for the zero register and [`SP`]
//! for the stack pointer; the decoder resolves the encoding's register 31 to one or the other
//! according to the instruction.

/// Register operand: 0..=30, ZR or SP.
pub type R = u8;
pub const ZR: R = 31;
pub const SP: R = 32;

fn bits(x: u32, hi: u32, lo: u32) -> u32 {
    (x >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}
fn bit(x: u32, b: u32) -> bool {
    (x >> b) & 1 != 0
}
fn sext(v: u64, width: u32) -> i64 {
    let s = 64 - width;
    ((v << s) as i64) >> s
}
/// Register field where 31 means the zero register.
fn rz(x: u32) -> R {
    x as R
}
/// Register field where 31 means SP.
fn rsp(x: u32) -> R {
    if x == 31 {
        SP
    } else {
        x as R
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cond {
    Eq = 0,
    Ne,
    Cs,
    Cc,
    Mi,
    Pl,
    Vs,
    Vc,
    Hi,
    Ls,
    Ge,
    Lt,
    Gt,
    Le,
    Al,
    Nv,
}

impl Cond {
    pub fn from_bits(b: u32) -> Cond {
        use Cond::*;
        [Eq, Ne, Cs, Cc, Mi, Pl, Vs, Vc, Hi, Ls, Ge, Lt, Gt, Le, Al, Nv][(b & 15) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Orr,
    Eor,
    Ands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

impl Shift {
    fn from_bits(b: u32) -> Shift {
        [Shift::Lsl, Shift::Lsr, Shift::Asr, Shift::Ror][(b & 3) as usize]
    }
}

/// Register extension for the extended-register forms (`option` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extend {
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

impl Extend {
    fn from_bits(b: u32) -> Extend {
        [Self::Uxtb, Self::Uxth, Self::Uxtw, Self::Uxtx, Self::Sxtb, Self::Sxth, Self::Sxtw, Self::Sxtx][(b & 7) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovOp {
    MovN,
    MovZ,
    MovK,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BfOp {
    Sbfm,
    Bfm,
    Ubfm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrKind {
    Br,
    Blr,
    Ret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CselOp {
    Csel,
    Csinc,
    Csinv,
    Csneg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dp1Op {
    Rbit,
    Rev16,
    Rev32,
    Rev,
    Clz,
    Cls,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dp2Op {
    Udiv,
    Sdiv,
    Lslv,
    Lsrv,
    Asrv,
    Rorv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dp3Op {
    Madd,
    Msub,
    Smaddl,
    Smsubl,
    Umaddl,
    Umsubl,
    Smulh,
    Umulh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Barrier {
    Dmb,
    Dsb,
    Isb,
    Clrex,
    Sb,
}

/// System registers reachable from EL0 that the translator knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysReg {
    Nzcv,
    Fpcr,
    Fpsr,
    TpidrEl0,
    TpidrroEl0,
    CntvctEl0,
    CntfrqEl0,
    DczidEl0,
    CtrEl0,
    /// DIT and SSBS: read as zero, writes ignored (no timing or speculation controls here).
    Ignored,
    /// An ID register Linux lets user space read (MIDR_EL1, ID_AA64*_EL1, ...): a constant
    /// describing what is implemented, consistent with the HWCAP bits (`ID_AA64ISAR0`).
    Id(u64),
}

/// ID_AA64ISAR0_EL1: AES with PMULL (2), SHA1 (1), SHA2 with SHA512 (2), CRC32 (1), SHA3 (1).
pub const ID_AA64ISAR0: u64 = (2 << 4) | (1 << 8) | (2 << 12) | (1 << 16) | (1 << 32);
/// ID_AA64PFR0_EL1: EL0 and EL1 AArch64 only; FP and AdvSIMD implemented without half
/// precision arithmetic (0).
pub const ID_AA64PFR0: u64 = 0x11;
/// MIDR_EL1: an ARM Cortex-A72 r0p3.
pub const MIDR: u64 = 0x410f_d083;

impl SysReg {
    fn decode(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> Option<SysReg> {
        use SysReg::*;
        Some(match (op0, op1, crn, crm, op2) {
            (3, 3, 4, 2, 0) => Nzcv,
            (3, 3, 4, 4, 0) => Fpcr,
            (3, 3, 4, 4, 1) => Fpsr,
            (3, 3, 13, 0, 2) => TpidrEl0,
            (3, 3, 13, 0, 3) => TpidrroEl0,
            (3, 3, 14, 0, 2) | (3, 3, 14, 0, 6) => CntvctEl0,
            (3, 3, 14, 0, 0) => CntfrqEl0,
            (3, 3, 0, 0, 7) => DczidEl0,
            (3, 3, 0, 0, 1) => CtrEl0,
            (3, 3, 4, 2, 5) | (3, 3, 4, 2, 6) => Ignored,
            // the ID registers Linux emulates for EL0 (the others read as zero)
            (3, 0, 0, 0, 0) => Id(MIDR),
            (3, 0, 0, 0, 5) => Id(0x8000_0000), // MPIDR_EL1
            (3, 0, 0, 0, 6) => Id(0),           // REVIDR_EL1
            (3, 0, 0, 4, 0) => Id(ID_AA64PFR0),
            (3, 0, 0, 6, 0) => Id(ID_AA64ISAR0),
            (3, 0, 0, 1..=7, _) => Id(0),
            _ => return None,
        })
    }
}

/// Cache maintenance instructions reachable from EL0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheOp {
    /// DC CVAU, CVAC, CVAP, CVADP, CIVAC: data cache clean/invalidate, no effect here.
    DcClean,
    /// DC ZVA: zero a block (DCZID_EL0 says it is prohibited, so programs should not use it).
    DcZva,
    /// IC IVAU: instruction cache invalidate; the point where translated code goes stale.
    IcIvau,
}

/// Addressing mode of a single-register load/store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Addr {
    /// [rn, #off]; `wb` = Pre (update before) / Post (update after) / None.
    Imm { rn: R, off: i64, wb: Writeback },
    /// [rn, rm, extend #shift]
    Reg { rn: R, rm: R, ext: Extend, shift: u8 },
    /// PC-relative literal: address = pc + off.
    Literal { off: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writeback {
    None,
    Pre,
    Post,
}

/// What a load/store does with the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LsKind {
    Store,
    /// Load, zero-extended to 64 bits.
    Load,
    /// Load, sign-extended to 64 bits (LDRSB/LDRSH/LDRSW Xt).
    LoadSx64,
    /// Load, sign-extended to 32 bits (LDRSB/LDRSH Wt), upper 32 bits zero.
    LoadSx32,
    /// FP/SIMD register store / load (B/H/S/D/Q), size up to 4 (16 bytes).
    StoreV,
    LoadV,
    Prefetch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inst {
    /// Xd = pc + off
    Adr { rd: R, off: i64 },
    /// Xd = (pc & !0xfff) + off
    Adrp { rd: R, off: i64 },
    AddSubImm { sf: bool, sub: bool, s: bool, rd: R, rn: R, imm: u64 },
    LogicImm { sf: bool, op: LogicOp, rd: R, rn: R, imm: u64 },
    MovWide { sf: bool, op: MovOp, rd: R, imm16: u16, shift: u8 },
    Bitfield { sf: bool, op: BfOp, rd: R, rn: R, immr: u8, imms: u8 },
    Extr { sf: bool, rd: R, rn: R, rm: R, lsb: u8 },

    B { off: i64, link: bool },
    BCond { cond: Cond, off: i64 },
    Cbz { sf: bool, nz: bool, rt: R, off: i64 },
    Tbz { nz: bool, rt: R, bit: u8, off: i64 },
    BrReg { kind: BrKind, rn: R },
    Svc { imm: u16 },
    Brk { imm: u16 },
    Nop,
    Barrier(Barrier),
    Mrs { rt: R, reg: SysReg },
    Msr { reg: SysReg, rt: R },
    Cache { op: CacheOp, rt: R },

    LogicReg { sf: bool, op: LogicOp, invert: bool, rd: R, rn: R, rm: R, shift: Shift, amount: u8 },
    AddSubReg { sf: bool, sub: bool, s: bool, rd: R, rn: R, rm: R, shift: Shift, amount: u8 },
    AddSubExt { sf: bool, sub: bool, s: bool, rd: R, rn: R, rm: R, ext: Extend, amount: u8 },
    AddSubCarry { sf: bool, sub: bool, s: bool, rd: R, rn: R, rm: R },
    /// CCMP/CCMN: if cond { flags = rn (-|+) op2 } else { flags = nzcv }.
    /// `imm` = Some(imm5) for the immediate form, else `rm` is used.
    CondCmp { sf: bool, neg: bool, rn: R, rm: R, imm: Option<u8>, nzcv: u8, cond: Cond },
    CondSel { sf: bool, op: CselOp, rd: R, rn: R, rm: R, cond: Cond },
    Dp1 { sf: bool, op: Dp1Op, rd: R, rn: R },
    Dp2 { sf: bool, op: Dp2Op, rd: R, rn: R, rm: R },
    Dp3 { sf: bool, op: Dp3Op, rd: R, rn: R, rm: R, ra: R },

    /// Single register load/store. `size` = log2 bytes (0..=4; 4 only for Q registers).
    LdSt { kind: LsKind, size: u8, rt: R, addr: Addr },
    /// Pair load/store; `addr` is always Addr::Imm. LDPSW is `LoadSx64` with size 2.
    LdStPair { kind: LsKind, size: u8, rt: R, rt2: R, addr: Addr },
    /// LDXR/LDAXR (acquire = A form)
    LdXr { size: u8, rt: R, rn: R, acquire: bool },
    /// STXR/STLXR: rs = status register
    StXr { size: u8, rs: R, rt: R, rn: R, release: bool },
    /// LDAR/LDLAR
    LdAr { size: u8, rt: R, rn: R },
    /// STLR/STLLR
    StLr { size: u8, rt: R, rn: R },

    // ---- Advanced SIMD / FP data movement (no arithmetic yet) ----
    /// DUP Vd.T, Rn (`size` = log2 element bytes)
    VDupGen { q: bool, size: u8, rd: R, rn: R },
    /// DUP Vd.T, Vn.Ts[index]
    VDupElem { q: bool, size: u8, rd: R, rn: R, index: u8 },
    /// INS Vd.Ts[index], Rn
    VInsGen { size: u8, rd: R, index: u8, rn: R },
    /// INS Vd.Ts[di], Vn.Ts[si]
    VInsElem { size: u8, rd: R, di: u8, rn: R, si: u8 },
    /// UMOV/SMOV Rd, Vn.Ts[index]; `sf` = X destination
    VMovToGen { size: u8, signed: bool, sf: bool, rd: R, rn: R, index: u8 },
    /// MOVI/MVNI (op Set), ORR/BIC (vector, immediate); `imm` is the 64-bit pattern
    VMovImm { q: bool, op: VImmOp, rd: R, imm: u64 },
    /// AND/BIC/ORR/ORN/EOR/BSL/BIT/BIF (vector)
    VLogic { q: bool, op: VLogicOp, rd: R, rn: R, rm: R },
    /// FMOV between a general register and an FP register (`size` 2 = S/W, 3 = D/X,
    /// `top` = the upper 64 bits of a vector register).
    FmovGen { to_fp: bool, size: u8, top: bool, rd: R, rn: R },
    /// FMOV Sd, Sn / FMOV Dd, Dn
    FmovReg { size: u8, rd: R, rn: R },
    // ---- scalar floating point translated to RISC-V F/D (`d` = double precision). The
    // instructions that can produce a NaN keep their encoding in `word`: when the RISC-V
    // result is a NaN, the interpreter redoes the instruction (A64 NaN propagation).
    FArith { d: bool, op: FArithOp, rd: R, rn: R, rm: R, word: u32 },
    /// RISC-V fused op (0x43 fmadd, 0x47 fmsub, 0x4b fnmsub, 0x4f fnmadd) of (rn * rm) and ra.
    FMadd { d: bool, rvop: u32, rd: R, rn: R, rm: R, ra: R, word: u32 },
    FAbsNeg { d: bool, neg: bool, rd: R, rn: R },
    FSqrt { d: bool, rd: R, rn: R, word: u32 },
    /// FCVT between single and double (`to_d`: single -> double)
    FCvtPrec { to_d: bool, rd: R, rn: R, word: u32 },
    /// FCMP/FCMPE (`zero`: compare with +0.0, `signal`: FCMPE)
    FCmp { d: bool, rn: R, rm: R, zero: bool, signal: bool },
    FCsel { d: bool, rd: R, rn: R, rm: R, cond: Cond },
    /// FCVT{N,P,M,Z,A}{S,U}: float to integer with a RISC-V rounding mode `rv_rm`.
    FToInt { d: bool, sf: bool, unsigned: bool, rv_rm: u32, rd: R, rn: R },
    /// SCVTF/UCVTF from a general register.
    IntToF { d: bool, sf: bool, unsigned: bool, rd: R, rn: R },
    FMovImm { d: bool, rd: R, imm: u64 },

    /// Any other SIMD/FP instruction the interpreter (`a64::simd`) handles: run through a
    /// helper call.
    Helper { word: u32 },

    Undefined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Nmul,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VImmOp {
    Set,
    Orr,
    Bic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VLogicOp {
    And,
    Bic,
    Orr,
    Orn,
    Eor,
    Bsl,
    Bit,
    Bif,
}

impl Inst {
    /// Does the instruction end a translation block?
    pub fn ends_block(&self) -> bool {
        matches!(
            self,
            Inst::B { .. }
                | Inst::BCond { .. }
                | Inst::Cbz { .. }
                | Inst::Tbz { .. }
                | Inst::BrReg { .. }
                | Inst::Svc { .. }
                | Inst::Brk { .. }
                | Inst::Undefined
                | Inst::Cache { op: CacheOp::IcIvau, .. }
                | Inst::Barrier(Barrier::Isb)
        )
    }

    /// Does it read the NZCV flags?
    pub fn reads_flags(&self) -> bool {
        match *self {
            Inst::BCond { cond, .. } => !matches!(cond, Cond::Al | Cond::Nv),
            Inst::CondSel { .. } | Inst::CondCmp { .. } => true,
            Inst::AddSubCarry { .. } => true,
            Inst::Mrs { reg: SysReg::Nzcv, .. } => true,
            Inst::FCsel { .. } => true,
            // FCSEL/FCCMP read the flags; treating every helper as a reader keeps the flags
            // in the state whenever an interpreted instruction runs.
            Inst::Helper { .. } => true,
            _ => false,
        }
    }

    /// Does it write all four NZCV flags?
    pub fn writes_flags(&self) -> bool {
        match *self {
            Inst::AddSubImm { s, .. } | Inst::AddSubReg { s, .. } | Inst::AddSubExt { s, .. } | Inst::AddSubCarry { s, .. } => s,
            Inst::LogicImm { op, .. } | Inst::LogicReg { op, .. } => op == LogicOp::Ands,
            Inst::CondCmp { .. } => true,
            Inst::Msr { reg: SysReg::Nzcv, .. } => true,
            Inst::FCmp { .. } => true,
            _ => false,
        }
    }
}

/// DecodeBitMasks for logical immediates: the immediate value, or None if reserved.
pub fn decode_bitmask(sf: bool, n: u32, imms: u32, immr: u32) -> Option<u64> {
    let combined = (n << 6) | (!imms & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    if len < 1 || (!sf && len > 5) {
        return None;
    }
    let levels = (1u32 << len) - 1;
    let s = imms & levels;
    let r = immr & levels;
    if s == levels {
        return None;
    }
    let esize = 1u32 << len;
    let ones = |n: u32| if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
    let welem = ones(s + 1);
    let rot = if r == 0 { welem } else { ((welem >> r) | (welem << (esize - r))) & ones(esize) };
    let mut out = 0u64;
    let mut i = 0;
    while i < 64 {
        out |= rot << i;
        i += esize;
    }
    Some(if sf { out } else { out & 0xffff_ffff })
}

/// A coarse description of the encoding group an instruction word belongs to (for messages
/// about unsupported instructions).
pub fn group_name(i: u32) -> &'static str {
    match bits(i, 28, 25) {
        0b0000 => "reserved (UDF) or SME",
        0b0010 => "SVE",
        0b1000 | 0b1001 => "data processing (immediate)",
        0b1010 | 0b1011 => "branch, exception or system",
        0b0100 | 0b0110 | 0b1100 | 0b1110 => {
            if bit(i, 26) {
                "SIMD/FP load/store"
            } else {
                "load/store"
            }
        }
        0b0101 | 0b1101 => "data processing (register)",
        0b0111 | 0b1111 => "SIMD/FP data processing",
        _ => "unallocated",
    }
}

pub fn decode(i: u32) -> Inst {
    let d = decode_native(i);
    if d == Inst::Undefined && crate::a64::simd::supported(i) {
        return Inst::Helper { word: i };
    }
    d
}

/// Instructions translated to RISC-V code directly (`Inst::Undefined` for the others,
/// including those the interpreter handles).
pub fn decode_native(i: u32) -> Inst {
    let op0 = bits(i, 28, 25);
    match op0 {
        0b1000 | 0b1001 => dp_imm(i),
        0b1010 | 0b1011 => branch_sys(i),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => ldst(i),
        0b0101 | 0b1101 => dp_reg(i),
        0b0111 | 0b1111 => simd_fp(i),
        _ => Inst::Undefined,
    }
}

fn dp_imm(i: u32) -> Inst {
    let sf = bit(i, 31);
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    match bits(i, 25, 23) {
        0b000 | 0b001 => {
            let imm = sext(((bits(i, 23, 5) << 2) | bits(i, 30, 29)) as u64, 21);
            if bit(i, 31) {
                Inst::Adrp { rd: rz(rd), off: imm << 12 }
            } else {
                Inst::Adr { rd: rz(rd), off: imm }
            }
        }
        0b010 => {
            let sub = bit(i, 30);
            let s = bit(i, 29);
            let mut imm = bits(i, 21, 10) as u64;
            if bit(i, 22) {
                imm <<= 12;
            }
            Inst::AddSubImm { sf, sub, s, rd: if s { rz(rd) } else { rsp(rd) }, rn: rsp(rn), imm }
        }
        0b100 => {
            let n = bits(i, 22, 22);
            if !sf && n == 1 {
                return Inst::Undefined;
            }
            let Some(imm) = decode_bitmask(sf, n, bits(i, 15, 10), bits(i, 21, 16)) else {
                return Inst::Undefined;
            };
            let op = [LogicOp::And, LogicOp::Orr, LogicOp::Eor, LogicOp::Ands][bits(i, 30, 29) as usize];
            let rd = if op == LogicOp::Ands { rz(rd) } else { rsp(rd) };
            Inst::LogicImm { sf, op, rd, rn: rz(rn), imm }
        }
        0b101 => {
            let hw = bits(i, 22, 21);
            if !sf && hw >= 2 {
                return Inst::Undefined;
            }
            let op = match bits(i, 30, 29) {
                0 => MovOp::MovN,
                2 => MovOp::MovZ,
                3 => MovOp::MovK,
                _ => return Inst::Undefined,
            };
            Inst::MovWide { sf, op, rd: rz(rd), imm16: bits(i, 20, 5) as u16, shift: (hw * 16) as u8 }
        }
        0b110 => {
            let n = bit(i, 22);
            let immr = bits(i, 21, 16);
            let imms = bits(i, 15, 10);
            if n != sf || (!sf && (immr >= 32 || imms >= 32)) {
                return Inst::Undefined;
            }
            let op = match bits(i, 30, 29) {
                0 => BfOp::Sbfm,
                1 => BfOp::Bfm,
                2 => BfOp::Ubfm,
                _ => return Inst::Undefined,
            };
            Inst::Bitfield { sf, op, rd: rz(rd), rn: rz(rn), immr: immr as u8, imms: imms as u8 }
        }
        0b111 => {
            let imms = bits(i, 15, 10);
            if bits(i, 30, 29) != 0 || bit(i, 22) != sf || bit(i, 21) || (!sf && imms >= 32) {
                return Inst::Undefined;
            }
            Inst::Extr { sf, rd: rz(rd), rn: rz(rn), rm: rz(bits(i, 20, 16)), lsb: imms as u8 }
        }
        _ => Inst::Undefined,
    }
}

fn branch_sys(i: u32) -> Inst {
    if bits(i, 30, 26) == 0b00101 {
        let off = sext(bits(i, 25, 0) as u64, 26) * 4;
        return Inst::B { off, link: bit(i, 31) };
    }
    if bits(i, 30, 25) == 0b011010 {
        let off = sext(bits(i, 23, 5) as u64, 19) * 4;
        return Inst::Cbz { sf: bit(i, 31), nz: bit(i, 24), rt: rz(bits(i, 4, 0)), off };
    }
    if bits(i, 30, 25) == 0b011011 {
        let off = sext(bits(i, 18, 5) as u64, 14) * 4;
        let b = (bits(i, 31, 31) << 5) | bits(i, 23, 19);
        return Inst::Tbz { nz: bit(i, 24), rt: rz(bits(i, 4, 0)), bit: b as u8, off };
    }
    if bits(i, 31, 24) == 0b0101_0100 {
        // B.cond (o0 = 0) and BC.cond (o0 = 1) behave the same for a translator.
        let off = sext(bits(i, 23, 5) as u64, 19) * 4;
        return Inst::BCond { cond: Cond::from_bits(bits(i, 3, 0)), off };
    }
    if bits(i, 31, 24) == 0b1101_0100 {
        let opc = bits(i, 23, 21);
        let ll = bits(i, 1, 0);
        let imm = bits(i, 20, 5) as u16;
        if bits(i, 4, 2) != 0 {
            return Inst::Undefined;
        }
        return match (opc, ll) {
            (0, 1) => Inst::Svc { imm },
            (1, 0) => Inst::Brk { imm },
            _ => Inst::Undefined,
        };
    }
    if bits(i, 31, 22) == 0b1101_0101_00 {
        return system(i);
    }
    if bits(i, 31, 25) == 0b110_1011 {
        // Unconditional branch (register)
        let opc = bits(i, 24, 21);
        let op2 = bits(i, 20, 16);
        let op3 = bits(i, 15, 10);
        let op4 = bits(i, 4, 0);
        let rn = rz(bits(i, 9, 5));
        if op2 != 0b11111 || op3 != 0 || op4 != 0 {
            return Inst::Undefined; // includes the pointer-authentication forms
        }
        return match opc {
            0 => Inst::BrReg { kind: BrKind::Br, rn },
            1 => Inst::BrReg { kind: BrKind::Blr, rn },
            2 => Inst::BrReg { kind: BrKind::Ret, rn },
            _ => Inst::Undefined,
        };
    }
    Inst::Undefined
}

fn system(i: u32) -> Inst {
    let l = bit(i, 21);
    let op0 = bits(i, 20, 19);
    let op1 = bits(i, 18, 16);
    let crn = bits(i, 15, 12);
    let crm = bits(i, 11, 8);
    let op2 = bits(i, 7, 5);
    let rt = bits(i, 4, 0);
    match (l, op0) {
        (false, 0) => {
            if crn == 0b0010 && rt == 31 && op1 == 3 {
                // HINT space: NOP, YIELD, WFE, WFI, SEV, SEVL, the PAC hints (PACIASP,
                // AUTIASP, ... are NOPs when the CPU has no pointer authentication, which is
                // what HWCAP tells the program), BTI, CSDB, ...
                return Inst::Nop;
            }
            if crn == 0b0100 && rt == 31 && op1 == 3 && (op2 == 1 || op2 == 2) {
                return Inst::Nop; // MSR SSBS/DIT, #imm
            }
            if crn == 0b0011 && rt == 31 && op1 == 3 {
                return match op2 {
                    0b010 => Inst::Barrier(Barrier::Clrex),
                    0b100 => Inst::Barrier(Barrier::Dsb),
                    0b101 => Inst::Barrier(Barrier::Dmb),
                    0b110 => Inst::Barrier(Barrier::Isb),
                    0b111 if crm == 0 => Inst::Barrier(Barrier::Sb),
                    _ => Inst::Undefined,
                };
            }
            Inst::Undefined
        }
        (false, 1) => {
            // SYS: cache maintenance by VA from EL0 (op1 = 3, CRn = 7).
            if op1 != 3 || crn != 7 {
                return Inst::Undefined;
            }
            let rt = rz(rt);
            match (crm, op2) {
                (4, 1) => Inst::Cache { op: CacheOp::DcZva, rt },
                (5, 1) => Inst::Cache { op: CacheOp::IcIvau, rt },
                (10, 1) | (11, 1) | (12, 1) | (13, 1) | (14, 1) => Inst::Cache { op: CacheOp::DcClean, rt },
                _ => Inst::Undefined,
            }
        }
        (_, 2) | (_, 3) => {
            let Some(reg) = SysReg::decode(op0, op1, crn, crm, op2) else {
                return Inst::Undefined;
            };
            if l {
                Inst::Mrs { rt: rz(rt), reg }
            } else {
                match reg {
                    SysReg::Nzcv | SysReg::Fpcr | SysReg::Fpsr | SysReg::TpidrEl0 => Inst::Msr { reg, rt: rz(rt) },
                    SysReg::Ignored => Inst::Nop,
                    _ => Inst::Undefined,
                }
            }
        }
        _ => Inst::Undefined,
    }
}

fn dp_reg(i: u32) -> Inst {
    let sf = bit(i, 31);
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let rm = bits(i, 20, 16);
    let op1 = bit(i, 28);
    let op2 = bits(i, 24, 21);
    if !op1 {
        if !bit(i, 24) {
            // logical (shifted register)
            let amount = bits(i, 15, 10);
            if !sf && amount >= 32 {
                return Inst::Undefined;
            }
            let op = [LogicOp::And, LogicOp::Orr, LogicOp::Eor, LogicOp::Ands][bits(i, 30, 29) as usize];
            return Inst::LogicReg {
                sf,
                op,
                invert: bit(i, 21),
                rd: rz(rd),
                rn: rz(rn),
                rm: rz(rm),
                shift: Shift::from_bits(bits(i, 23, 22)),
                amount: amount as u8,
            };
        }
        let sub = bit(i, 30);
        let s = bit(i, 29);
        if !bit(i, 21) {
            let amount = bits(i, 15, 10);
            let sh = bits(i, 23, 22);
            if sh == 3 || (!sf && amount >= 32) {
                return Inst::Undefined;
            }
            return Inst::AddSubReg {
                sf,
                sub,
                s,
                rd: rz(rd),
                rn: rz(rn),
                rm: rz(rm),
                shift: Shift::from_bits(sh),
                amount: amount as u8,
            };
        }
        let amount = bits(i, 12, 10);
        if bits(i, 23, 22) != 0 || amount > 4 {
            return Inst::Undefined;
        }
        return Inst::AddSubExt {
            sf,
            sub,
            s,
            rd: if s { rz(rd) } else { rsp(rd) },
            rn: rsp(rn),
            rm: rz(rm),
            ext: Extend::from_bits(bits(i, 15, 13)),
            amount: amount as u8,
        };
    }
    if bit(i, 24) {
        // data-processing (3 source)
        if bits(i, 30, 29) != 0 {
            return Inst::Undefined;
        }
        let o0 = bit(i, 15);
        let op = match (bits(i, 23, 21), o0) {
            (0, false) => Dp3Op::Madd,
            (0, true) => Dp3Op::Msub,
            (1, false) if sf => Dp3Op::Smaddl,
            (1, true) if sf => Dp3Op::Smsubl,
            (2, false) if sf => Dp3Op::Smulh,
            (5, false) if sf => Dp3Op::Umaddl,
            (5, true) if sf => Dp3Op::Umsubl,
            (6, false) if sf => Dp3Op::Umulh,
            _ => return Inst::Undefined,
        };
        return Inst::Dp3 { sf, op, rd: rz(rd), rn: rz(rn), rm: rz(rm), ra: rz(bits(i, 14, 10)) };
    }
    match op2 {
        0b0000 => {
            if bits(i, 15, 10) != 0 {
                return Inst::Undefined;
            }
            Inst::AddSubCarry { sf, sub: bit(i, 30), s: bit(i, 29), rd: rz(rd), rn: rz(rn), rm: rz(rm) }
        }
        0b0010 => {
            if !bit(i, 29) || bit(i, 10) || bit(i, 4) {
                return Inst::Undefined;
            }
            let imm = if bit(i, 11) { Some(rm as u8) } else { None };
            Inst::CondCmp {
                sf,
                neg: !bit(i, 30),
                rn: rz(rn),
                rm: rz(rm),
                imm,
                nzcv: bits(i, 3, 0) as u8,
                cond: Cond::from_bits(bits(i, 15, 12)),
            }
        }
        0b0100 => {
            if bit(i, 29) {
                return Inst::Undefined;
            }
            let op = match (bit(i, 30), bits(i, 11, 10)) {
                (false, 0) => CselOp::Csel,
                (false, 1) => CselOp::Csinc,
                (true, 0) => CselOp::Csinv,
                (true, 1) => CselOp::Csneg,
                _ => return Inst::Undefined,
            };
            Inst::CondSel { sf, op, rd: rz(rd), rn: rz(rn), rm: rz(rm), cond: Cond::from_bits(bits(i, 15, 12)) }
        }
        0b0110 => {
            if bit(i, 29) {
                return Inst::Undefined;
            }
            let opc = bits(i, 15, 10);
            if bit(i, 30) {
                if rm != 0 {
                    return Inst::Undefined;
                }
                let op = match (opc, sf) {
                    (0, _) => Dp1Op::Rbit,
                    (1, _) => Dp1Op::Rev16,
                    (2, false) => Dp1Op::Rev,
                    (2, true) => Dp1Op::Rev32,
                    (3, true) => Dp1Op::Rev,
                    (4, _) => Dp1Op::Clz,
                    (5, _) => Dp1Op::Cls,
                    _ => return Inst::Undefined,
                };
                Inst::Dp1 { sf, op, rd: rz(rd), rn: rz(rn) }
            } else {
                let op = match opc {
                    2 => Dp2Op::Udiv,
                    3 => Dp2Op::Sdiv,
                    8 => Dp2Op::Lslv,
                    9 => Dp2Op::Lsrv,
                    10 => Dp2Op::Asrv,
                    11 => Dp2Op::Rorv,
                    _ => return Inst::Undefined,
                };
                Inst::Dp2 { sf, op, rd: rz(rd), rn: rz(rn), rm: rz(rm) }
            }
        }
        _ => Inst::Undefined,
    }
}

fn ldst(i: u32) -> Inst {
    let size = bits(i, 31, 30);
    let v = bit(i, 26);
    let rt = bits(i, 4, 0);
    let rn = bits(i, 9, 5);

    // Load register (literal)
    if bits(i, 29, 27) == 0b011 && bits(i, 25, 24) == 0 {
        let off = sext(bits(i, 23, 5) as u64, 19) * 4;
        let addr = Addr::Literal { off };
        let opc = size;
        return if v {
            match opc {
                0 => Inst::LdSt { kind: LsKind::LoadV, size: 2, rt: rt as R, addr },
                1 => Inst::LdSt { kind: LsKind::LoadV, size: 3, rt: rt as R, addr },
                2 => Inst::LdSt { kind: LsKind::LoadV, size: 4, rt: rt as R, addr },
                _ => Inst::Undefined,
            }
        } else {
            match opc {
                0 => Inst::LdSt { kind: LsKind::Load, size: 2, rt: rz(rt), addr },
                1 => Inst::LdSt { kind: LsKind::Load, size: 3, rt: rz(rt), addr },
                2 => Inst::LdSt { kind: LsKind::LoadSx64, size: 2, rt: rz(rt), addr },
                _ => Inst::LdSt { kind: LsKind::Prefetch, size: 3, rt: rz(rt), addr },
            }
        };
    }

    // Load/store exclusive and ordered
    if bits(i, 29, 24) == 0b001000 && !v {
        let o2 = bit(i, 23);
        let l = bit(i, 22);
        let o1 = bit(i, 21);
        let rs = bits(i, 20, 16);
        let o0 = bit(i, 15);
        let rt2 = bits(i, 14, 10);
        let sz = size as u8;
        let rn = rsp(rn);
        if o1 {
            return Inst::Undefined; // pairs (LDXP/STXP) and CAS (LSE)
        }
        if !o2 {
            if rt2 != 31 {
                return Inst::Undefined;
            }
            return if l {
                if rs != 31 {
                    return Inst::Undefined;
                }
                Inst::LdXr { size: sz, rt: rz(rt), rn, acquire: o0 }
            } else {
                Inst::StXr { size: sz, rs: rz(rs), rt: rz(rt), rn, release: o0 }
            };
        }
        if rs != 31 || rt2 != 31 {
            return Inst::Undefined;
        }
        // LDAR/LDLAR (o0 = 1/0), STLR/STLLR; the "LO" (limited ordering) forms are at least
        // as strong when implemented as the ordinary acquire/release forms.
        return if l { Inst::LdAr { size: sz, rt: rz(rt), rn } } else { Inst::StLr { size: sz, rt: rz(rt), rn } };
    }

    // Load/store pair
    if bits(i, 29, 27) == 0b101 {
        let opc = size;
        let l = bit(i, 22);
        let imm7 = sext(bits(i, 21, 15) as u64, 7);
        let rt2 = bits(i, 14, 10);
        let wb = match bits(i, 24, 23) {
            0 | 2 => Writeback::None,
            1 => Writeback::Post,
            _ => Writeback::Pre,
        };
        let (kind, sz) = if v {
            if opc == 3 {
                return Inst::Undefined;
            }
            (if l { LsKind::LoadV } else { LsKind::StoreV }, 2 + opc)
        } else {
            match (opc, l) {
                (0, false) => (LsKind::Store, 2),
                (0, true) => (LsKind::Load, 2),
                (1, true) if bits(i, 24, 23) != 0 => (LsKind::LoadSx64, 2),
                (2, false) => (LsKind::Store, 3),
                (2, true) => (LsKind::Load, 3),
                _ => return Inst::Undefined,
            }
        };
        let (rt, rt2) = if v { (rt as R, rt2 as R) } else { (rz(rt), rz(rt2)) };
        let addr = Addr::Imm { rn: rsp(rn), off: imm7 << sz, wb };
        return Inst::LdStPair { kind, size: sz as u8, rt, rt2, addr };
    }

    // Load/store register (immediate and register offset)
    if bits(i, 29, 27) == 0b111 {
        let opc = bits(i, 23, 22);
        let (kind, sz) = if v {
            let sz = if size == 0 && opc >= 2 { 4 } else { size };
            let kind = if opc & 1 == 1 { LsKind::LoadV } else { LsKind::StoreV };
            if size != 0 && opc >= 2 {
                return Inst::Undefined;
            }
            (kind, sz)
        } else {
            let kind = match (opc, size) {
                (0, _) => LsKind::Store,
                (1, _) => LsKind::Load,
                (2, 3) => LsKind::Prefetch,
                (2, _) => LsKind::LoadSx64,
                (3, 0) | (3, 1) => LsKind::LoadSx32,
                _ => return Inst::Undefined,
            };
            (kind, size)
        };
        let rtr = if v { rt as R } else { rz(rt) };
        if bit(i, 24) {
            let off = (bits(i, 21, 10) as i64) << sz;
            return Inst::LdSt { kind, size: sz as u8, rt: rtr, addr: Addr::Imm { rn: rsp(rn), off, wb: Writeback::None } };
        }
        let imm9 = sext(bits(i, 20, 12) as u64, 9);
        if !bit(i, 21) {
            let wb = match bits(i, 11, 10) {
                0 | 2 => Writeback::None, // LDUR / LDTR (unprivileged = normal at EL0)
                1 => Writeback::Post,
                _ => Writeback::Pre,
            };
            // No prefetch with writeback; no unprivileged (LDTR/STTR) prefetch or SIMD forms.
            let unpriv = bits(i, 11, 10) == 0b10;
            if (kind == LsKind::Prefetch && wb != Writeback::None) || (unpriv && (v || kind == LsKind::Prefetch)) {
                return Inst::Undefined;
            }
            return Inst::LdSt { kind, size: sz as u8, rt: rtr, addr: Addr::Imm { rn: rsp(rn), off: imm9, wb } };
        }
        if bits(i, 11, 10) == 0b10 {
            let option = bits(i, 15, 13);
            if option & 2 == 0 {
                return Inst::Undefined;
            }
            let shift = if bit(i, 12) { sz as u8 } else { 0 };
            let addr = Addr::Reg { rn: rsp(rn), rm: rz(bits(i, 20, 16)), ext: Extend::from_bits(option), shift };
            return Inst::LdSt { kind, size: sz as u8, rt: rtr, addr };
        }
        return Inst::Undefined; // atomics (LSE), LDRAA/LDRAB
    }
    Inst::Undefined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basics() {
        // mov x0, #1 = movz x0, #1
        assert_eq!(decode(0xd2800020), Inst::MovWide { sf: true, op: MovOp::MovZ, rd: 0, imm16: 1, shift: 0 });
        // svc #0
        assert_eq!(decode(0xd4000001), Inst::Svc { imm: 0 });
        // ret
        assert_eq!(decode(0xd65f03c0), Inst::BrReg { kind: BrKind::Ret, rn: 30 });
        // nop, paciasp, autiasp, bti c
        for w in [0xd503201f, 0xd503233f, 0xd50323bf, 0xd503245f] {
            assert_eq!(decode(w), Inst::Nop, "{w:08x}");
        }
        // add sp, sp, #16
        assert_eq!(decode(0x910043ff), Inst::AddSubImm { sf: true, sub: false, s: false, rd: SP, rn: SP, imm: 16 });
        // cmp x1, x2 = subs xzr, x1, x2
        assert_eq!(
            decode(0xeb02003f),
            Inst::AddSubReg { sf: true, sub: true, s: true, rd: ZR, rn: 1, rm: 2, shift: Shift::Lsl, amount: 0 }
        );
        // stp x29, x30, [sp, #-16]!
        assert_eq!(
            decode(0xa9bf7bfd),
            Inst::LdStPair { kind: LsKind::Store, size: 3, rt: 29, rt2: 30, addr: Addr::Imm { rn: SP, off: -16, wb: Writeback::Pre } }
        );
        // ldr x0, [x1, x2, lsl #3]
        assert_eq!(
            decode(0xf8627820),
            Inst::LdSt { kind: LsKind::Load, size: 3, rt: 0, addr: Addr::Reg { rn: 1, rm: 2, ext: Extend::Uxtx, shift: 3 } }
        );
        // mrs x0, tpidr_el0
        assert_eq!(decode(0xd53bd040), Inst::Mrs { rt: 0, reg: SysReg::TpidrEl0 });
        // and x0, x1, #0xff
        assert_eq!(decode(0x92401c20), Inst::LogicImm { sf: true, op: LogicOp::And, rd: 0, rn: 1, imm: 0xff });
        // udf #0
        assert_eq!(decode(0x00000000), Inst::Undefined);
    }

    #[test]
    fn bitmask_imms() {
        // orr w0, wzr, #0x55555555 -> N=0 immr=0 imms=0b111100
        assert_eq!(decode_bitmask(false, 0, 0b111100, 0), Some(0x5555_5555));
        assert_eq!(decode_bitmask(true, 1, 0b000000, 0), Some(1));
        assert_eq!(decode_bitmask(true, 1, 0b111111, 0), None);
        assert_eq!(decode_bitmask(true, 0, 0b110011, 0), Some(0x0f0f_0f0f_0f0f_0f0f));
    }
}

/// AdvSIMDExpandImm for the modified-immediate group (without the FP forms, handled by the
/// caller).
fn adv_simd_expand_imm(op: bool, cmode: u32, imm8: u64) -> u64 {
    let rep32 = |v: u64| v | (v << 32);
    let rep16 = |v: u64| v * 0x0001_0001_0001_0001;
    match cmode >> 1 {
        0 => rep32(imm8),
        1 => rep32(imm8 << 8),
        2 => rep32(imm8 << 16),
        3 => rep32(imm8 << 24),
        4 => rep16(imm8),
        5 => rep16(imm8 << 8),
        6 => {
            if cmode & 1 == 0 {
                rep32((imm8 << 8) | 0xff)
            } else {
                rep32((imm8 << 16) | 0xffff)
            }
        }
        _ => {
            if !op {
                imm8 * 0x0101_0101_0101_0101
            } else {
                let mut r = 0u64;
                for k in 0..8 {
                    if (imm8 >> k) & 1 != 0 {
                        r |= 0xff << (8 * k);
                    }
                }
                r
            }
        }
    }
}

/// Scalar FP instructions translated to RISC-V F/D directly (the rest goes to the
/// interpreter).
fn fp_native(i: u32) -> Option<Inst> {
    let rd = bits(i, 4, 0) as R;
    let rn = bits(i, 9, 5) as R;
    let rm = bits(i, 20, 16) as R;
    let ftype = bits(i, 23, 22);
    if ftype > 1 {
        return None;
    }
    let d = ftype == 1;
    if i & 0xff20_7c00 == 0x1e20_4000 {
        return match bits(i, 20, 15) {
            1 => Some(Inst::FAbsNeg { d, neg: false, rd, rn }),
            2 => Some(Inst::FAbsNeg { d, neg: true, rd, rn }),
            3 => Some(Inst::FSqrt { d, rd, rn, word: i }),
            4 if d => Some(Inst::FCvtPrec { to_d: false, rd, rn, word: i }),
            5 if !d => Some(Inst::FCvtPrec { to_d: true, rd, rn, word: i }),
            _ => None,
        };
    }
    if i & 0xff20_0c00 == 0x1e20_0800 {
        let op = match bits(i, 15, 12) {
            0 => FArithOp::Mul,
            1 => FArithOp::Div,
            2 => FArithOp::Add,
            3 => FArithOp::Sub,
            8 => FArithOp::Nmul,
            _ => return None,
        };
        return Some(Inst::FArith { d, op, rd, rn, rm, word: i });
    }
    if i & 0xff00_0000 == 0x1f00_0000 {
        let rvop = match (bit(i, 21), bit(i, 15)) {
            (false, false) => 0x43, // FMADD  a + n*m
            (false, true) => 0x4b,  // FMSUB  a - n*m   = fnmsub
            (true, false) => 0x4f,  // FNMADD -a - n*m  = fnmadd
            (true, true) => 0x47,   // FNMSUB -a + n*m  = fmsub
        };
        return Some(Inst::FMadd { d, rvop, rd, rn, rm, ra: bits(i, 14, 10) as R, word: i });
    }
    if i & 0xff20_fc07 == 0x1e20_2000 {
        return Some(Inst::FCmp { d, rn, rm, zero: bit(i, 3), signal: bit(i, 4) });
    }
    if i & 0xff20_0c00 == 0x1e20_0c00 {
        return Some(Inst::FCsel { d, rd, rn, rm, cond: Cond::from_bits(bits(i, 15, 12)) });
    }
    if i & 0xff20_1fe0 == 0x1e20_1000 {
        let imm8 = bits(i, 20, 13) as u64;
        let a = (imm8 >> 7) & 1;
        let b = (imm8 >> 6) & 1;
        let c = imm8 & 0x3f;
        let imm = if d {
            (a << 63) | ((b ^ 1) << 62) | (if b == 1 { 0xff << 54 } else { 0 }) | (c << 48)
        } else {
            (a << 31) | ((b ^ 1) << 30) | (if b == 1 { 0x1f << 25 } else { 0 }) | (c << 19)
        };
        return Some(Inst::FMovImm { d, rd, imm });
    }
    if i & 0x7f20_fc00 == 0x1e20_0000 {
        let sf = bit(i, 31);
        let (rmode, opc) = (bits(i, 20, 19), bits(i, 18, 16));
        return match (rmode, opc) {
            (0, 2) | (0, 3) => Some(Inst::IntToF { d, sf, unsigned: opc == 3, rd, rn: rz(rn as u32) }),
            (_, 0) | (_, 1) | (0, 4) | (0, 5) => {
                let rv_rm = match (rmode, opc) {
                    (0, 4) | (0, 5) => 4, // ties away -> RMM
                    (0, _) => 0,          // N -> RNE
                    (1, _) => 3,          // P -> RUP
                    (2, _) => 2,          // M -> RDN
                    _ => 1,               // Z -> RTZ
                };
                Some(Inst::FToInt { d, sf, unsigned: opc & 1 == 1, rv_rm, rd: rz(rd as u32), rn })
            }
            _ => None,
        };
    }
    None
}

fn simd_fp(i: u32) -> Inst {
    let rd = bits(i, 4, 0) as R;
    let rn = bits(i, 9, 5) as R;
    let q = bit(i, 30);
    // Advanced SIMD copy
    if i & 0x9fe0_8400 == 0x0e00_0400 {
        let op = bit(i, 29);
        let imm5 = bits(i, 20, 16);
        let imm4 = bits(i, 14, 11);
        let size = imm5.trailing_zeros();
        if size > 3 {
            return Inst::Undefined;
        }
        let index = (imm5 >> (size + 1)) as u8;
        let size8 = size as u8;
        if op {
            if !q {
                return Inst::Undefined;
            }
            let si = (imm4 >> size) as u8;
            return Inst::VInsElem { size: size8, rd, di: index, rn, si };
        }
        return match imm4 {
            0b0000 => {
                if size == 3 && !q {
                    return Inst::Undefined;
                }
                Inst::VDupElem { q, size: size8, rd, rn, index }
            }
            0b0001 => {
                if size == 3 && !q {
                    return Inst::Undefined;
                }
                Inst::VDupGen { q, size: size8, rd, rn: rz(rn as u32) }
            }
            0b0011 if q => Inst::VInsGen { size: size8, rd, index, rn: rz(rn as u32) },
            0b0101 => {
                // SMOV: W destination for B/H, X destination for B/H/S
                if size == 3 || (!q && size == 2) {
                    return Inst::Undefined;
                }
                Inst::VMovToGen { size: size8, signed: true, sf: q, rd: rz(rd as u32), rn, index }
            }
            0b0111 => {
                // UMOV: W destination for B/H/S, X destination for D
                if (q && size != 3) || (!q && size == 3) {
                    return Inst::Undefined;
                }
                Inst::VMovToGen { size: size8, signed: false, sf: q, rd: rz(rd as u32), rn, index }
            }
            _ => Inst::Undefined,
        };
    }
    // Advanced SIMD modified immediate
    if i & 0x9ff8_0c00 == 0x0f00_0400 {
        let op = bit(i, 29);
        let cmode = bits(i, 15, 12);
        let imm8 = ((bits(i, 18, 16) << 5) | bits(i, 9, 5)) as u64;
        if cmode == 0b1111 {
            // FMOV (vector, immediate)
            let a = (imm8 >> 7) & 1;
            let b = (imm8 >> 6) & 1;
            let cdefgh = imm8 & 0x3f;
            if !op {
                let v = (a << 31) | ((b ^ 1) << 30) | (if b == 1 { 0x1f << 25 } else { 0 }) | (cdefgh << 19);
                return Inst::VMovImm { q, op: VImmOp::Set, rd, imm: v | (v << 32) };
            }
            if !q {
                return Inst::Undefined;
            }
            let v = (a << 63) | ((b ^ 1) << 62) | (if b == 1 { 0xff << 54 } else { 0 }) | (cdefgh << 48);
            return Inst::VMovImm { q, op: VImmOp::Set, rd, imm: v };
        }
        let imm = adv_simd_expand_imm(op, cmode, imm8);
        let (vop, imm) = match (cmode, op) {
            (0b1110, _) => (VImmOp::Set, imm),
            (c, false) if c & 1 == 0 || c >= 0b1100 => (VImmOp::Set, imm),
            (c, true) if c & 1 == 0 || c >= 0b1100 => (VImmOp::Set, !imm),
            (_, false) => (VImmOp::Orr, imm),
            (_, true) => (VImmOp::Bic, imm),
        };
        return Inst::VMovImm { q, op: vop, rd, imm };
    }
    // Advanced SIMD three same, logical (opcode 00011)
    if i & 0x9f20_fc00 == 0x0e20_1c00 {
        let u = bit(i, 29);
        let size = bits(i, 23, 22);
        let op = match (u, size) {
            (false, 0) => VLogicOp::And,
            (false, 1) => VLogicOp::Bic,
            (false, 2) => VLogicOp::Orr,
            (false, _) => VLogicOp::Orn,
            (true, 0) => VLogicOp::Eor,
            (true, 1) => VLogicOp::Bsl,
            (true, 2) => VLogicOp::Bit,
            (true, _) => VLogicOp::Bif,
        };
        return Inst::VLogic { q, op, rd, rn, rm: bits(i, 20, 16) as R };
    }
    // Conversion between floating-point and integer: the FMOV forms here, the conversions
    // in fp_native
    if i & 0x7f20_fc00 == 0x1e20_0000 {
        let sf = bit(i, 31);
        let ftype = bits(i, 23, 22);
        let rmode = bits(i, 20, 19);
        let opcode = bits(i, 18, 16);
        if opcode != 0b110 && opcode != 0b111 {
            return fp_native(i).unwrap_or(Inst::Undefined);
        }
        let to_fp = opcode == 0b111;
        let (size, top) = match (sf, ftype, rmode) {
            (false, 0, 0) => (2, false),
            (true, 1, 0) => (3, false),
            (true, 2, 1) => (3, true),
            _ => return Inst::Undefined,
        };
        let (rd, rn) = if to_fp { (rd, rz(rn as u32)) } else { (rz(rd as u32), rn) };
        return Inst::FmovGen { to_fp, size, top, rd, rn };
    }
    // FMOV (register): floating-point data-processing (1 source), opcode 000000
    if i & 0xff3f_fc00 == 0x1e20_4000 {
        return match bits(i, 23, 22) {
            0 => Inst::FmovReg { size: 2, rd, rn },
            1 => Inst::FmovReg { size: 3, rd, rn },
            _ => Inst::Undefined,
        };
    }
    if let Some(inst) = fp_native(i) {
        return inst;
    }
    Inst::Undefined
}
