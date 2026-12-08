//! Interpreter for Advanced SIMD (NEON) and floating-point instructions.
//!
//! Translated code calls `exec` through a helper pointer in `CpuState` for every SIMD/FP
//! instruction that is not translated to RISC-V code directly. The interpreter follows the
//! A64 semantics, including NaN propagation (FPProcessNaNs), the default NaN, the saturating
//! float-to-integer conversions and the signed-zero rules of FMIN/FMAX. Arithmetic uses
//! the host's IEEE operations under the host rounding mode, which `MSR FPCR` keeps equal
//! to FPCR.RMode. Not modelled: FPCR.FZ/DN/AH, half precision arithmetic, the reciprocal
//! estimate instructions, and FPSR.IDC.
//!
//! `exec(st, w, false)` only decodes: it returns whether the instruction is handled without
//! touching the state; the decoder uses it to decide between a helper call and "undefined".
//!
//! Memory accesses (LD1/ST1 and friends) go straight to guest memory (= host memory).

use crate::state::CpuState;

fn bits(x: u32, hi: u32, lo: u32) -> u32 {
    (x >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}
fn bit(x: u32, b: u32) -> bool {
    (x >> b) & 1 != 0
}
fn mask(es: u32) -> u128 {
    if es >= 128 {
        u128::MAX
    } else {
        (1u128 << es) - 1
    }
}
fn el(v: u128, es: u32, i: u32) -> u64 {
    ((v >> (es * i)) & mask(es)) as u64
}
fn set_el(v: &mut u128, es: u32, i: u32, x: u64) {
    let m = mask(es) << (es * i);
    *v = (*v & !m) | (((x as u128) & mask(es)) << (es * i));
}
fn sx(x: u64, es: u32) -> i64 {
    if es >= 64 {
        x as i64
    } else {
        ((x << (64 - es)) as i64) >> (64 - es)
    }
}
fn umax_of(es: u32) -> u64 {
    if es >= 64 {
        u64::MAX
    } else {
        (1u64 << es) - 1
    }
}
fn smax_of(es: u32) -> i64 {
    (umax_of(es) >> 1) as i64
}
fn smin_of(es: u32) -> i64 {
    -smax_of(es) - 1
}

fn vget(st: &CpuState, n: u32) -> u128 {
    let v = st.vreg[n as usize];
    (v[0] as u128) | ((v[1] as u128) << 64)
}
fn vset(st: &mut CpuState, n: u32, v: u128) {
    st.vreg[n as usize] = [v as u64, (v >> 64) as u64];
}
/// Write a result of 64 (q = false) or 128 bits.
fn vset_q(st: &mut CpuState, n: u32, v: u128, q: bool) {
    vset(st, n, if q { v } else { v & mask(64) });
}
fn xget(st: &CpuState, r: u32) -> u64 {
    if r == 31 {
        0
    } else {
        st.x[r as usize]
    }
}
fn xget_sp(st: &CpuState, r: u32) -> u64 {
    st.x[r as usize]
}
fn xset(st: &mut CpuState, r: u32, v: u64) {
    if r != 31 {
        st.x[r as usize] = v;
    }
}

// ---------------------------------------------------------------- floating point

const QC: u64 = 1 << 27;

/// Floating-point operations on raw bits of width 16 (half, only for conversions), 32 or 64.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fw {
    S,
    D,
}

impl Fw {
    fn bits(self) -> u32 {
        match self {
            Fw::S => 32,
            Fw::D => 64,
        }
    }
    fn is_nan(self, a: u64) -> bool {
        match self {
            Fw::S => f32::from_bits(a as u32).is_nan(),
            Fw::D => f64::from_bits(a).is_nan(),
        }
    }
    fn is_snan(self, a: u64) -> bool {
        match self {
            Fw::S => self.is_nan(a) && a & 0x0040_0000 == 0,
            Fw::D => self.is_nan(a) && a & 0x0008_0000_0000_0000 == 0,
        }
    }
    fn quiet(self, a: u64) -> u64 {
        match self {
            Fw::S => a | 0x0040_0000,
            Fw::D => a | 0x0008_0000_0000_0000,
        }
    }
    fn default_nan(self) -> u64 {
        match self {
            Fw::S => 0x7fc0_0000,
            Fw::D => 0x7ff8_0000_0000_0000,
        }
    }
    fn sign(self) -> u64 {
        1u64 << (self.bits() - 1)
    }
    fn to_f64(self, a: u64) -> f64 {
        match self {
            Fw::S => f32::from_bits(a as u32) as f64,
            Fw::D => f64::from_bits(a),
        }
    }
    /// Result of an operation on non-NaN inputs: a NaN there is the default NaN.
    fn res32(r: f32) -> u64 {
        if r.is_nan() {
            0x7fc0_0000
        } else {
            r.to_bits() as u64
        }
    }
    fn res64(r: f64) -> u64 {
        if r.is_nan() {
            0x7ff8_0000_0000_0000
        } else {
            r.to_bits()
        }
    }
    fn is_zero(self, a: u64) -> bool {
        a & !self.sign() & umax_of(self.bits()) == 0
    }
    fn is_inf(self, a: u64) -> bool {
        match self {
            Fw::S => f32::from_bits(a as u32).is_infinite(),
            Fw::D => f64::from_bits(a).is_infinite(),
        }
    }
}

/// FPProcessNaNs for two operands.
fn nans2(w: Fw, a: u64, b: u64) -> Option<u64> {
    if w.is_snan(a) {
        Some(w.quiet(a))
    } else if w.is_snan(b) {
        Some(w.quiet(b))
    } else if w.is_nan(a) {
        Some(a)
    } else if w.is_nan(b) {
        Some(b)
    } else {
        None
    }
}

fn nans3(w: Fw, a: u64, b: u64, c: u64) -> Option<u64> {
    for x in [a, b, c] {
        if w.is_snan(x) {
            return Some(w.quiet(x));
        }
    }
    for x in [a, b, c] {
        if w.is_nan(x) {
            return Some(x);
        }
    }
    None
}

#[derive(Clone, Copy)]
enum FOp {
    Add,
    Sub,
    Mul,
    Div,
    Max,
    Min,
    MaxNm,
    MinNm,
    Nmul,
}

fn fbin(op: FOp, w: Fw, a: u64, b: u64) -> u64 {
    if let FOp::MaxNm | FOp::MinNm = op {
        // a quiet NaN against a number gives the number
        let (an, bn) = (w.is_nan(a) && !w.is_snan(a), w.is_nan(b) && !w.is_snan(b));
        if an && !bn && !w.is_nan(b) {
            return fbin(if let FOp::MaxNm = op { FOp::Max } else { FOp::Min }, w, b, b);
        }
        if bn && !an && !w.is_nan(a) {
            return fbin(if let FOp::MaxNm = op { FOp::Max } else { FOp::Min }, w, a, a);
        }
    }
    if let Some(n) = nans2(w, a, b) {
        return n;
    }
    match w {
        Fw::S => {
            let (x, y) = (f32::from_bits(a as u32), f32::from_bits(b as u32));
            Fw::res32(match op {
                FOp::Add => x + y,
                FOp::Sub => x - y,
                FOp::Mul => x * y,
                FOp::Div => x / y,
                FOp::Nmul => -(x * y),
                FOp::Max | FOp::MaxNm => {
                    if x == y {
                        f32::from_bits((a & b) as u32)
                    } else if x > y {
                        x
                    } else {
                        y
                    }
                }
                FOp::Min | FOp::MinNm => {
                    if x == y {
                        f32::from_bits((a | b) as u32)
                    } else if x < y {
                        x
                    } else {
                        y
                    }
                }
            })
        }
        Fw::D => {
            let (x, y) = (f64::from_bits(a), f64::from_bits(b));
            Fw::res64(match op {
                FOp::Add => x + y,
                FOp::Sub => x - y,
                FOp::Mul => x * y,
                FOp::Div => x / y,
                FOp::Nmul => -(x * y),
                FOp::Max | FOp::MaxNm => {
                    if x == y {
                        f64::from_bits(a & b)
                    } else if x > y {
                        x
                    } else {
                        y
                    }
                }
                FOp::Min | FOp::MinNm => {
                    if x == y {
                        f64::from_bits(a | b)
                    } else if x < y {
                        x
                    } else {
                        y
                    }
                }
            })
        }
    }
}

/// FPMulAdd: addend + n * m, fused. `neg_prod`/`neg_add` give FMSUB/FNMADD/FNMSUB/FMLS.
fn fmuladd(w: Fw, addend: u64, n: u64, m: u64) -> u64 {
    let s = w.sign();
    let inf_zero = (w.is_inf(n) && w.is_zero(m)) || (w.is_zero(n) && w.is_inf(m));
    if w.is_nan(addend) && !w.is_snan(addend) && inf_zero && !w.is_nan(n) && !w.is_nan(m) {
        return w.default_nan();
    }
    if let Some(r) = nans3(w, addend, n, m) {
        return r;
    }
    let _ = s;
    match w {
        Fw::S => Fw::res32(f32::from_bits(n as u32).mul_add(f32::from_bits(m as u32), f32::from_bits(addend as u32))),
        Fw::D => Fw::res64(f64::from_bits(n).mul_add(f64::from_bits(m), f64::from_bits(addend))),
    }
}

fn fun1(w: Fw, a: u64, f: impl Fn(f64) -> f64, f32f: impl Fn(f32) -> f32) -> u64 {
    if w.is_nan(a) {
        return if w.is_snan(a) { w.quiet(a) } else { a };
    }
    match w {
        Fw::S => Fw::res32(f32f(f32::from_bits(a as u32))),
        Fw::D => Fw::res64(f(f64::from_bits(a))),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Round {
    TiesEven,
    TiesAway,
    Floor,
    Ceil,
    Zero,
}

fn round_f64(x: f64, r: Round) -> f64 {
    match r {
        Round::TiesEven => x.round_ties_even(),
        Round::TiesAway => x.round(),
        Round::Floor => x.floor(),
        Round::Ceil => x.ceil(),
        Round::Zero => x.trunc(),
    }
}
fn round_f32(x: f32, r: Round) -> f32 {
    match r {
        Round::TiesEven => x.round_ties_even(),
        Round::TiesAway => x.round(),
        Round::Floor => x.floor(),
        Round::Ceil => x.ceil(),
        Round::Zero => x.trunc(),
    }
}

/// The rounding mode FPCR selects (used by FRINTX/FRINTI and the "current mode" forms).
fn fpcr_round(st: &CpuState) -> Round {
    match (st.fpcr >> 22) & 3 {
        0 => Round::TiesEven,
        1 => Round::Ceil,
        2 => Round::Floor,
        _ => Round::Zero,
    }
}

fn frint(w: Fw, a: u64, r: Round) -> u64 {
    fun1(w, a, |x| round_f64(x, r), |x| round_f32(x, r))
}

/// FPToFixed: float to (un)signed integer of `ibits` bits with `fbits` fraction bits,
/// saturating; NaN gives 0. Sets FPSR.IOC/IXC like the hardware would only via the host
/// flags of the operations used (good enough: exceptions are not trapped).
fn f2i(w: Fw, a: u64, r: Round, fbits: u32, ibits: u32, unsigned: bool) -> u64 {
    let mut x = w.to_f64(a);
    if x.is_nan() {
        return 0;
    }
    if fbits > 0 {
        x *= (2.0f64).powi(fbits as i32);
    }
    let x = round_f64(x, r);
    match (ibits, unsigned) {
        (64, false) => x as i64 as u64,
        (64, true) => x as u64,
        (32, false) => x as i32 as u32 as u64,
        (_, true) => x as u32 as u64,
        _ => x as i32 as u32 as u64,
    }
}

/// FixedToFP: integer (zero- or sign-extended to 64 bits as given) to float.
fn i2f(w: Fw, x: u64, signed: bool, fbits: u32) -> u64 {
    match w {
        Fw::D => {
            let mut r = if signed { x as i64 as f64 } else { x as f64 };
            if fbits > 0 {
                r /= (2.0f64).powi(fbits as i32);
            }
            r.to_bits()
        }
        Fw::S => {
            let mut r = if signed { x as i64 as f32 } else { x as f32 };
            if fbits > 0 {
                r /= (2.0f32).powi(fbits as i32);
            }
            r.to_bits() as u64
        }
    }
}

/// FCVT between single and double, keeping NaN payloads like A64 does.
fn fcvt(from: Fw, to: Fw, a: u64) -> u64 {
    if from.is_nan(a) {
        let q = from.quiet(a);
        return match (from, to) {
            (Fw::D, Fw::S) => ((q >> 63) << 31) | 0x7fc0_0000 | ((q >> 29) & 0x003f_ffff),
            (Fw::S, Fw::D) => ((q >> 31) << 63) | 0x7ff8_0000_0000_0000 | ((q & 0x003f_ffff) << 29),
            _ => q,
        };
    }
    match (from, to) {
        (Fw::D, Fw::S) => (f64::from_bits(a) as f32).to_bits() as u64,
        (Fw::S, Fw::D) => (f32::from_bits(a as u32) as f64).to_bits(),
        _ => a,
    }
}

/// FPCompare -> NZCV (bits 3..0).
fn fcmp(w: Fw, a: u64, b: u64) -> u64 {
    if w.is_nan(a) || w.is_nan(b) {
        return 0b0011;
    }
    let (x, y) = (w.to_f64(a), w.to_f64(b));
    if x == y {
        0b0110
    } else if x < y {
        0b1000
    } else {
        0b0010
    }
}

fn set_nzcv(st: &mut CpuState, f: u64) {
    st.n = (f >> 3) & 1;
    st.z = (f >> 2) & 1;
    st.c = (f >> 1) & 1;
    st.v = f & 1;
}

fn cond_holds(st: &CpuState, cond: u32) -> bool {
    let r = match cond >> 1 {
        0 => st.z == 1,
        1 => st.c == 1,
        2 => st.n == 1,
        3 => st.v == 1,
        4 => st.c == 1 && st.z == 0,
        5 => st.n == st.v,
        6 => st.n == st.v && st.z == 0,
        _ => true,
    };
    if cond & 1 == 1 && cond != 15 {
        !r
    } else {
        r
    }
}

/// VFPExpandImm
fn fp_imm(w: Fw, imm8: u64) -> u64 {
    let a = (imm8 >> 7) & 1;
    let b = (imm8 >> 6) & 1;
    let cdefgh = imm8 & 0x3f;
    match w {
        Fw::S => (a << 31) | ((b ^ 1) << 30) | (if b == 1 { 0x1f << 25 } else { 0 }) | (cdefgh << 19),
        Fw::D => (a << 63) | ((b ^ 1) << 62) | (if b == 1 { 0xff << 54 } else { 0 }) | (cdefgh << 48),
    }
}

fn ftype(t: u32) -> Option<Fw> {
    match t {
        0 => Some(Fw::S),
        1 => Some(Fw::D),
        _ => None,
    }
}

/// Write a scalar FP result: the rest of the vector register is zeroed.
fn fset(st: &mut CpuState, d: u32, w: Fw, v: u64) {
    vset(st, d, (v & umax_of(w.bits())) as u128);
}
fn fget(st: &CpuState, n: u32, w: Fw) -> u64 {
    (vget(st, n) as u64) & umax_of(w.bits())
}

// ---------------------------------------------------------------- scalar FP groups

fn fp_scalar(st: &mut CpuState, w: u32, run: bool) -> Option<bool> {
    let rd = bits(w, 4, 0);
    let rn = bits(w, 9, 5);
    let rm = bits(w, 20, 16);
    // data-processing 1 source
    if w & 0xff20_7c00 == 0x1e20_4000 {
        let opc = bits(w, 20, 15);
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        let ok = matches!(opc, 0..=5 | 8..=12 | 14 | 15) && !(opc == 4 && fw == Fw::S) && !(opc == 5 && fw == Fw::D);
        if !ok || !run {
            return Some(ok);
        }
        let a = fget(st, rn, fw);
        let r = match opc {
            0 => a,
            1 => a & !fw.sign(),
            2 => a ^ fw.sign(),
            3 => fun1(fw, a, f64::sqrt, f32::sqrt),
            4 => {
                fset(st, rd, Fw::S, fcvt(fw, Fw::S, a));
                return Some(true);
            }
            5 => {
                fset(st, rd, Fw::D, fcvt(fw, Fw::D, a));
                return Some(true);
            }
            8 => frint(fw, a, Round::TiesEven),
            9 => frint(fw, a, Round::Ceil),
            10 => frint(fw, a, Round::Floor),
            11 => frint(fw, a, Round::Zero),
            12 => frint(fw, a, Round::TiesAway),
            _ => frint(fw, a, fpcr_round(st)), // FRINTX, FRINTI
        };
        fset(st, rd, fw, r);
        return Some(true);
    }
    // data-processing 2 source
    if w & 0xff20_0c00 == 0x1e20_0800 {
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        let op = match bits(w, 15, 12) {
            0 => FOp::Mul,
            1 => FOp::Div,
            2 => FOp::Add,
            3 => FOp::Sub,
            4 => FOp::Max,
            5 => FOp::Min,
            6 => FOp::MaxNm,
            7 => FOp::MinNm,
            8 => FOp::Nmul,
            _ => return Some(false),
        };
        if run {
            let r = match op {
                // FNMUL = FPNeg(FPMul(..)): the sign of a NaN result flips too
                FOp::Nmul => fbin(FOp::Mul, fw, fget(st, rn, fw), fget(st, rm, fw)) ^ fw.sign(),
                _ => fbin(op, fw, fget(st, rn, fw), fget(st, rm, fw)),
            };
            fset(st, rd, fw, r);
        }
        return Some(true);
    }
    // data-processing 3 source
    if w & 0xff00_0000 == 0x1f00_0000 {
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        if run {
            let o1 = bit(w, 21);
            let o0 = bit(w, 15);
            let ra = bits(w, 14, 10);
            let (a, n, m) = (fget(st, ra, fw), fget(st, rn, fw), fget(st, rm, fw));
            let s = fw.sign();
            // FMADD: a + n*m; FMSUB: a - n*m; FNMADD: -a - n*m; FNMSUB: -a + n*m.
            // FPNeg flips the sign bit of NaNs too.
            let a2 = if o1 { a ^ s } else { a };
            let n2 = if o0 != o1 { n ^ s } else { n };
            fset(st, rd, fw, fmuladd(fw, a2, n2, m));
        }
        return Some(true);
    }
    // compare
    if w & 0xff20_fc07 == 0x1e20_2000 {
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        if run {
            let a = fget(st, rn, fw);
            let b = if bit(w, 3) { 0 } else { fget(st, rm, fw) };
            set_nzcv(st, fcmp(fw, a, b));
        }
        return Some(true);
    }
    // conditional compare
    if w & 0xff20_0c00 == 0x1e20_0400 {
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        if run {
            let f = if cond_holds(st, bits(w, 15, 12)) { fcmp(fw, fget(st, rn, fw), fget(st, rm, fw)) } else { bits(w, 3, 0) as u64 };
            set_nzcv(st, f);
        }
        return Some(true);
    }
    // conditional select
    if w & 0xff20_0c00 == 0x1e20_0c00 {
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        if run {
            let v = if cond_holds(st, bits(w, 15, 12)) { fget(st, rn, fw) } else { fget(st, rm, fw) };
            fset(st, rd, fw, v);
        }
        return Some(true);
    }
    // immediate
    if w & 0xff20_1fe0 == 0x1e20_1000 {
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        if run {
            fset(st, rd, fw, fp_imm(fw, bits(w, 20, 13) as u64));
        }
        return Some(true);
    }
    // conversion to/from integer (FMOV forms are translated directly, but handled here too)
    if w & 0x7f20_fc00 == 0x1e20_0000 {
        let sf = bit(w, 31);
        let rmode = bits(w, 20, 19);
        let opc = bits(w, 18, 16);
        let ibits = if sf { 64 } else { 32 };
        if opc == 6 || opc == 7 {
            return Some(false); // FMOV: translated natively
        }
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        let round = match (rmode, opc) {
            (0, 0 | 1) => Round::TiesEven,
            (0, 4 | 5) => Round::TiesAway,
            (1, 0 | 1) => Round::Ceil,
            (2, 0 | 1) => Round::Floor,
            (3, 0 | 1) => Round::Zero,
            (0, 2 | 3) => Round::TiesEven,
            _ => return Some(false),
        };
        if run {
            if opc == 2 || opc == 3 {
                let x = xget(st, rn);
                let x = if sf { x } else if opc == 2 { x as u32 as i32 as i64 as u64 } else { x as u32 as u64 };
                fset(st, rd, fw, i2f(fw, x, opc == 2, 0));
            } else {
                let r = f2i(fw, fget(st, rn, fw), round, 0, ibits, opc & 1 == 1);
                xset(st, rd, r);
            }
        }
        return Some(true);
    }
    // conversion to/from fixed point
    if w & 0x7f20_0000 == 0x1e00_0000 {
        let sf = bit(w, 31);
        let rmode = bits(w, 20, 19);
        let opc = bits(w, 18, 16);
        let scale = bits(w, 15, 10);
        let Some(fw) = ftype(bits(w, 23, 22)) else { return Some(false) };
        if !sf && scale < 32 {
            return Some(false);
        }
        let fbits = 64 - scale;
        let ok = matches!((rmode, opc), (0, 2) | (0, 3) | (3, 0) | (3, 1));
        if !ok || !run {
            return Some(ok);
        }
        if rmode == 0 {
            let x = xget(st, rn);
            let x = if sf { x } else if opc == 2 { x as u32 as i32 as i64 as u64 } else { x as u32 as u64 };
            fset(st, rd, fw, i2f(fw, x, opc == 2, fbits));
        } else {
            xset(st, rd, f2i(fw, fget(st, rn, fw), Round::Zero, fbits, if sf { 64 } else { 32 }, opc == 1));
        }
        return Some(true);
    }
    None
}

// ---------------------------------------------------------------- loads and stores

unsafe fn load_n(addr: u64, n: u32) -> u64 {
    match n {
        1 => (addr as *const u8).read() as u64,
        2 => (addr as *const u16).read_unaligned() as u64,
        4 => (addr as *const u32).read_unaligned() as u64,
        _ => (addr as *const u64).read_unaligned(),
    }
}
unsafe fn store_n(addr: u64, n: u32, v: u64) {
    match n {
        1 => (addr as *mut u8).write(v as u8),
        2 => (addr as *mut u16).write_unaligned(v as u16),
        4 => (addr as *mut u32).write_unaligned(v as u32),
        _ => (addr as *mut u64).write_unaligned(v),
    }
}

fn ldst_multiple(st: &mut CpuState, w: u32, run: bool) -> bool {
    let q = bit(w, 30);
    let l = bit(w, 22);
    let post = bit(w, 23);
    let rm = bits(w, 20, 16);
    let opcode = bits(w, 15, 12);
    let size = bits(w, 11, 10);
    let rn = bits(w, 9, 5);
    let rt = bits(w, 4, 0);
    let (rpt, selem) = match opcode {
        0b0000 => (1, 4),
        0b0010 => (4, 1),
        0b0100 => (1, 3),
        0b0110 => (3, 1),
        0b0111 => (1, 1),
        0b1000 => (1, 2),
        0b1010 => (2, 1),
        _ => return false,
    };
    if size == 3 && !q && selem != 1 {
        return false;
    }
    if !post && rm != 0 {
        return false;
    }
    if !run {
        return true;
    }
    let esize = 8u32 << size;
    let ebytes = esize / 8;
    let elements = (if q { 128 } else { 64 }) / esize;
    let base = xget_sp(st, rn);
    let mut off = 0u64;
    for r in 0..rpt {
        // registers rt+r.. are loaded/stored element-interleaved across `selem` registers
        let mut regs: Vec<u128> = (0..selem).map(|s| if l { 0 } else { vget(st, (rt + r + s) % 32) }).collect();
        for e in 0..elements {
            for (s, reg) in regs.iter_mut().enumerate() {
                let a = base.wrapping_add(off);
                unsafe {
                    if l {
                        set_el(reg, esize, e, load_n(a, ebytes));
                    } else {
                        store_n(a, ebytes, el(*reg, esize, e));
                    }
                }
                let _ = s;
                off += ebytes as u64;
            }
        }
        if l {
            for (s, reg) in regs.iter().enumerate() {
                vset_q(st, (rt + r + s as u32) % 32, *reg, q);
            }
        }
    }
    if post {
        let inc = if rm == 31 { off } else { xget(st, rm) };
        st.x[rn as usize] = base.wrapping_add(inc);
    }
    true
}

fn ldst_single(st: &mut CpuState, w: u32, run: bool) -> bool {
    let q = bit(w, 30);
    let l = bit(w, 22);
    let post = bit(w, 23);
    let r = bit(w, 21) as u32;
    let rm = bits(w, 20, 16);
    let opcode = bits(w, 15, 13);
    let s = bit(w, 12) as u32;
    let size = bits(w, 11, 10);
    let rn = bits(w, 9, 5);
    let rt = bits(w, 4, 0);
    let selem = (((opcode & 1) << 1) | r) + 1;
    let (scale, index, replicate) = match opcode >> 1 {
        0 => (0u32, (q as u32) << 3 | s << 2 | size, false),
        1 => {
            if size & 1 != 0 {
                return false;
            }
            (1, (q as u32) << 2 | s << 1 | (size >> 1), false)
        }
        2 => {
            if size & 2 != 0 {
                return false;
            }
            if size & 1 == 0 {
                (2, (q as u32) << 1 | s, false)
            } else {
                if s != 0 {
                    return false;
                }
                (3, q as u32, false)
            }
        }
        _ => {
            if !l || s != 0 {
                return false;
            }
            (size, 0, true)
        }
    };
    if !post && rm != 0 {
        return false;
    }
    if !run {
        return true;
    }
    let esize = 8u32 << scale;
    let ebytes = esize / 8;
    let base = xget_sp(st, rn);
    let mut off = 0u64;
    for k in 0..selem {
        let t = (rt + k) % 32;
        let a = base.wrapping_add(off);
        unsafe {
            if replicate {
                let x = load_n(a, ebytes);
                let mut v = 0u128;
                for e in 0..(128 / esize) {
                    set_el(&mut v, esize, e, x);
                }
                vset_q(st, t, v, q);
            } else if l {
                let mut v = vget(st, t);
                set_el(&mut v, esize, index, load_n(a, ebytes));
                vset(st, t, v);
            } else {
                store_n(a, ebytes, el(vget(st, t), esize, index));
            }
        }
        off += ebytes as u64;
    }
    if post {
        let inc = if rm == 31 { off } else { xget(st, rm) };
        st.x[rn as usize] = base.wrapping_add(inc);
    }
    true
}

// ---------------------------------------------------------------- integer vector helpers

fn sat_s(x: i128, es: u32, st: &mut CpuState) -> u64 {
    let (lo, hi) = (smin_of(es) as i128, smax_of(es) as i128);
    if x < lo || x > hi {
        st.fpsr |= QC;
    }
    x.clamp(lo, hi) as i64 as u64
}
fn sat_u(x: i128, es: u32, st: &mut CpuState) -> u64 {
    let hi = umax_of(es) as i128;
    if x < 0 || x > hi {
        st.fpsr |= QC;
    }
    x.clamp(0, hi) as u64
}

/// Shift by a signed register amount (SSHL/USHL family), `round` for the rounding forms.
fn shl_reg(x: u64, sh: i64, es: u32, signed: bool, round: bool) -> u64 {
    let v: i128 = if signed { sx(x, es) as i128 } else { x as i128 };
    let r = if sh >= 0 {
        if sh >= 128 {
            0
        } else {
            v << sh
        }
    } else {
        let s = (-sh).min(127);
        let add = if round { 1i128 << (s - 1) } else { 0 };
        (v + add) >> s
    };
    (r as u64) & umax_of(es)
}

fn int3_op(st: &mut CpuState, opcode: u32, u: bool, es: u32, a: u64, b: u64, d: u64) -> Option<u64> {
    let (sa, sb) = (sx(a, es) as i128, sx(b, es) as i128);
    let (ua, ub) = (a as i128, b as i128);
    let m = umax_of(es);
    Some(match (opcode, u) {
        (0b00000, false) => (((sa + sb) >> 1) as u64) & m,
        (0b00000, true) => (((ua + ub) >> 1) as u64) & m,
        (0b00001, false) => sat_s(sa + sb, es, st) & m,
        (0b00001, true) => sat_u(ua + ub, es, st),
        (0b00010, false) => (((sa + sb + 1) >> 1) as u64) & m,
        (0b00010, true) => (((ua + ub + 1) >> 1) as u64) & m,
        (0b00100, false) => (((sa - sb) >> 1) as u64) & m,
        (0b00100, true) => (((ua - ub) >> 1) as u64) & m,
        (0b00101, false) => sat_s(sa - sb, es, st) & m,
        (0b00101, true) => sat_u(ua - ub, es, st),
        (0b00110, false) => if sa > sb { m } else { 0 },
        (0b00110, true) => if ua > ub { m } else { 0 },
        (0b00111, false) => if sa >= sb { m } else { 0 },
        (0b00111, true) => if ua >= ub { m } else { 0 },
        (0b01000, s) => shl_reg(a, sx(b & 0xff, 8), es, !s, false),
        (0b01010, s) => shl_reg(a, sx(b & 0xff, 8), es, !s, true),
        (0b01100, false) => if sa > sb { a } else { b },
        (0b01100, true) => if ua > ub { a } else { b },
        (0b01101, false) => if sa < sb { a } else { b },
        (0b01101, true) => if ua < ub { a } else { b },
        (0b01110, false) => ((sa - sb).unsigned_abs() as u64) & m,
        (0b01110, true) => ((ua - ub).unsigned_abs() as u64) & m,
        (0b01111, false) => (d.wrapping_add((sa - sb).unsigned_abs() as u64)) & m,
        (0b01111, true) => (d.wrapping_add((ua - ub).unsigned_abs() as u64)) & m,
        (0b10000, false) => a.wrapping_add(b) & m,
        (0b10000, true) => a.wrapping_sub(b) & m,
        (0b10001, false) => if a & b != 0 { m } else { 0 },
        (0b10001, true) => if a == b { m } else { 0 },
        (0b10010, false) => d.wrapping_add(a.wrapping_mul(b)) & m,
        (0b10010, true) => d.wrapping_sub(a.wrapping_mul(b)) & m,
        (0b10011, false) => a.wrapping_mul(b) & m,
        (0b10011, true) => {
            // PMUL (bytes only)
            let mut r = 0u64;
            for k in 0..8 {
                if (b >> k) & 1 != 0 {
                    r ^= a << k;
                }
            }
            r & m
        }
        (0b10110, false) | (0b10110, true) => {
            // SQDMULH / SQRDMULH
            let p = 2 * sa * sb + if u { 1i128 << (es - 1) } else { 0 };
            sat_s(p >> es, es, st) & m
        }
        _ => return None,
    })
}

fn fp3_op(st: &mut CpuState, opcode: u32, u: bool, hi: bool, w: Fw, a: u64, b: u64, d: u64) -> Option<u64> {
    let all = umax_of(w.bits());
    let _ = &st;
    Some(match (opcode, u, hi) {
        (0b11000, false, false) => fbin(FOp::MaxNm, w, a, b),
        (0b11000, false, true) => fbin(FOp::MinNm, w, a, b),
        (0b11001, false, false) => fmuladd(w, d, a, b),
        (0b11001, false, true) => fmuladd(w, d, a ^ w.sign(), b),
        (0b11010, false, false) => fbin(FOp::Add, w, a, b),
        (0b11010, false, true) => fbin(FOp::Sub, w, a, b),
        (0b11010, true, true) => fbin(FOp::Sub, w, a, b) & !w.sign(), // FABD = FPAbs(FPSub), NaNs too
        (0b11011, true, false) => fbin(FOp::Mul, w, a, b),
        (0b11100, false, false) => if fcmp(w, a, b) == 0b0110 { all } else { 0 },
        (0b11100, true, false) => if matches!(fcmp(w, a, b), 0b0110 | 0b0010) { all } else { 0 },
        (0b11100, true, true) => if fcmp(w, a, b) == 0b0010 { all } else { 0 },
        (0b11101, true, false) => if matches!(fcmp(w, a & !w.sign(), b & !w.sign()), 0b0110 | 0b0010) { all } else { 0 },
        (0b11101, true, true) => if fcmp(w, a & !w.sign(), b & !w.sign()) == 0b0010 { all } else { 0 },
        (0b11110, false, false) => fbin(FOp::Max, w, a, b),
        (0b11110, false, true) => fbin(FOp::Min, w, a, b),
        (0b11111, true, false) => fbin(FOp::Div, w, a, b),
        _ => return None,
    })
}

/// Advanced SIMD three same (vector and scalar).
fn three_same(st: &mut CpuState, w: u32, run: bool, scalar: bool) -> bool {
    let q = bit(w, 30) || scalar;
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    let rm = bits(w, 20, 16);
    let opcode = bits(w, 15, 11);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    if opcode == 0b00011 {
        return false; // logical: translated natively (vector form only)
    }
    let fp = opcode >= 0b11000;
    let pairwise_int = matches!(opcode, 0b10100 | 0b10101) || (opcode == 0b10111 && !u);
    let pairwise_fp = fp && u && matches!(opcode, 0b11000 | 0b11010 | 0b11110) && !(opcode == 0b11010 && size >> 1 == 1);
    if fp {
        let w64 = size & 1 == 1;
        if w64 && !q {
            return false;
        }
        let fw = if w64 { Fw::D } else { Fw::S };
        let es = fw.bits();
        let hi = size >> 1 == 1;
        if scalar && pairwise_fp {
            return false;
        }
        if pairwise_fp {
            if !run {
                return true;
            }
            let op = match (opcode, hi) {
                (0b11000, false) => FOp::MaxNm,
                (0b11000, true) => FOp::MinNm,
                (0b11010, false) => FOp::Add,
                (0b11110, false) => FOp::Max,
                _ => FOp::Min,
            };
            let (a, b) = (vget(st, rn), vget(st, rm));
            let n = (if q { 128 } else { 64 }) / es;
            let mut r = 0u128;
            for i in 0..n {
                let src = if i < n / 2 { a } else { b };
                let j = (i % (n / 2)) * 2;
                set_el(&mut r, es, i, fbin(op, fw, el(src, es, j), el(src, es, j + 1)));
            }
            vset_q(st, rd, r, q);
            return true;
        }
        if fp3_op(st, opcode, u, hi, fw, 0, 0, 0).is_none() {
            return false;
        }
        // scalar FP three-same: only the compares and FABD
        if scalar && !matches!((opcode, u, hi), (0b11100, _, _) | (0b11101, true, _) | (0b11010, true, true)) {
            return false;
        }
        if !run {
            return true;
        }
        let (a, b, d) = (vget(st, rn), vget(st, rm), vget(st, rd));
        let n = if scalar { 1 } else { (if q { 128 } else { 64 }) / es };
        let mut r = 0u128;
        for i in 0..n {
            let v = fp3_op(st, opcode, u, hi, fw, el(a, es, i), el(b, es, i), el(d, es, i)).unwrap();
            set_el(&mut r, es, i, v);
        }
        vset_q(st, rd, r, q && !scalar);
        return true;
    }
    let es = 8u32 << size;
    if size == 3 && !q {
        return false;
    }
    if scalar {
        // scalar forms: only D-sized ADD/SUB/CMxx/SSHL/USHL and saturating ops of any size
        let ok = match opcode {
            0b10000 | 0b10001 | 0b00110 | 0b00111 | 0b01000 | 0b01010 => size == 3,
            0b00001 | 0b00101 => true,
            _ => false,
        };
        if !ok || !run {
            return ok;
        }
        let v = int3_op(st, opcode, u, es, el(vget(st, rn), es, 0), el(vget(st, rm), es, 0), 0).unwrap();
        vset(st, rd, v as u128);
        return true;
    }
    if pairwise_int {
        if size == 3 && opcode != 0b10111 {
            return false;
        }
        if !run {
            return true;
        }
        let (a, b) = (vget(st, rn), vget(st, rm));
        let n = (if q { 128 } else { 64 }) / es;
        let mut r = 0u128;
        for i in 0..n {
            let src = if i < n / 2 { a } else { b };
            let j = (i % (n / 2)) * 2;
            let (x, y) = (el(src, es, j), el(src, es, j + 1));
            let v = match (opcode, u) {
                (0b10111, _) => x.wrapping_add(y) & umax_of(es),
                (0b10100, false) => if sx(x, es) > sx(y, es) { x } else { y },
                (0b10100, true) => x.max(y),
                (0b10101, false) => if sx(x, es) < sx(y, es) { x } else { y },
                _ => x.min(y),
            };
            set_el(&mut r, es, i, v);
        }
        vset_q(st, rd, r, q);
        return true;
    }
    if size == 3 && !matches!(opcode, 0b10000 | 0b10001 | 0b00110 | 0b00111 | 0b01000 | 0b01010 | 0b00001 | 0b00101) {
        return false;
    }
    if matches!(opcode, 0b10011) && u && size != 0 {
        return false;
    }
    if matches!(opcode, 0b10010 | 0b10011 | 0b10110) && size == 3 {
        return false;
    }
    if matches!(opcode, 0b10110) && size == 0 {
        return false;
    }
    if int3_op(st, opcode, u, es, 0, 0, 0).is_none() {
        return false;
    }
    if !run {
        return true;
    }
    let (a, b, d) = (vget(st, rn), vget(st, rm), vget(st, rd));
    let n = (if q { 128 } else { 64 }) / es;
    let mut r = 0u128;
    for i in 0..n {
        let v = int3_op(st, opcode, u, es, el(a, es, i), el(b, es, i), el(d, es, i)).unwrap();
        set_el(&mut r, es, i, v);
    }
    vset_q(st, rd, r, q);
    true
}

/// Advanced SIMD three different (widening/narrowing).
fn three_diff(st: &mut CpuState, w: u32, run: bool) -> bool {
    let q = bit(w, 30);
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    let rm = bits(w, 20, 16);
    let opcode = bits(w, 15, 12);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    if size == 3 && opcode != 0b1110 {
        return false;
    }
    if !matches!(opcode, 0b0000..=0b1100 | 0b1110) || opcode == 0b1001 || opcode == 0b1011 || (opcode == 0b1110 && (u || size == 1 || size == 2)) {
        return false;
    }
    if !run {
        return true;
    }
    let es = 8u32 << size;
    let (a, b, d) = (vget(st, rn), vget(st, rm), vget(st, rd));
    let half = if q { 64 } else { 0 };
    let (ah, bh) = ((a >> half) & mask(64), (b >> half) & mask(64));
    let ext = |x: u64| -> i128 {
        if u {
            x as i128
        } else {
            sx(x, es) as i128
        }
    };
    let n = 64 / es;
    let mut r = 0u128;
    let wes = es * 2;
    match opcode {
        0b0100 | 0b0110 => {
            // ADDHN/RADDHN, SUBHN/RSUBHN: narrow the high halves of a 2*es sum
            let mut out = if q { d & mask(64) } else { 0 };
            for i in 0..(64 / es) {
                let (x, y) = (el(a, wes, i), el(b, wes, i));
                let s = if opcode == 0b0100 { x.wrapping_add(y) } else { x.wrapping_sub(y) };
                let s = if u { s.wrapping_add(1u64 << (es - 1)) } else { s };
                set_el(&mut out, es, i + if q { 64 / es } else { 0 }, s >> es);
            }
            vset(st, rd, out);
            return true;
        }
        0b1110 => {
            // PMULL (8 -> 16) and PMULL (64 -> 128)
            // (branch-free: the operands may be keys, as in GHASH)
            if size == 3 {
                vset(st, rd, crate::a64::crypto::clmul64(el(ah, 64, 0), el(bh, 64, 0)));
                return true;
            }
            for i in 0..n {
                let (x, y) = (el(ah, es, i), el(bh, es, i));
                let mut p = 0u64;
                for k in 0..8 {
                    p ^= (x << k) & 0u64.wrapping_sub((y >> k) & 1);
                }
                set_el(&mut r, wes, i, p);
            }
            vset(st, rd, r);
            return true;
        }
        _ => {}
    }
    for i in 0..n {
        let (x, y) = (ext(el(ah, es, i)), ext(el(bh, es, i)));
        let dv = el(d, wes, i);
        let wide_a = if u { el(a, wes, i) as i128 } else { sx(el(a, wes, i), wes) as i128 };
        let v: i128 = match opcode {
            0b0000 => x + y,
            0b0001 => wide_a + y,
            0b0010 => x - y,
            0b0011 => wide_a - y,
            0b0101 => dv as i128 + (x - y).abs(),
            0b0111 => (x - y).abs(),
            0b1000 => dv as i128 + x * y,
            0b1010 => dv as i128 - x * y,
            0b1100 => x * y,
            _ => return false,
        };
        set_el(&mut r, wes, i, v as u64);
    }
    vset(st, rd, r);
    true
}

/// Advanced SIMD two-register miscellaneous (vector and scalar).
fn two_misc(st: &mut CpuState, w: u32, run: bool, scalar: bool) -> bool {
    let q = bit(w, 30) || scalar;
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    let opcode = bits(w, 16, 12);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    let es = 8u32 << size;
    let a = vget(st, rn);
    let d = vget(st, rd);
    let n = if scalar { 1 } else { (if q { 128 } else { 64 }) / es };
    // FP forms: opcode 01100..01111 with size<1>=1, 10110..11111
    let fpw = if size & 1 == 1 { Fw::D } else { Fw::S };
    let fes = fpw.bits();
    let fp_n = if scalar { 1 } else { (if q { 128 } else { 64 }) / fes };
    let hi = size >> 1 == 1;
    macro_rules! ok {
        ($c:expr) => {{
            if !$c {
                return false;
            }
            if !run {
                return true;
            }
        }};
    }
    let mut r = 0u128;
    match (opcode, u) {
        // narrowing: XTN, SQXTN, UQXTN, SQXTUN, FCVTN, FCVTXN
        (0b10010, _) | (0b10100, _) => {
            ok!(size != 3 && !(scalar && opcode == 0b10010 && !u));
            let wes = es * 2;
            let mut out = if q && !scalar { d & mask(64) } else { 0 };
            let base = if q && !scalar { 64 / es } else { 0 };
            for i in 0..(if scalar { 1 } else { 64 / es }) {
                let x = el(a, wes, i);
                let v = match (opcode, u) {
                    (0b10010, false) => x & umax_of(es),
                    (0b10010, true) => sat_u(sx(x, wes) as i128, es, st),
                    (0b10100, false) => sat_s(sx(x, wes) as i128, es, st) & umax_of(es),
                    _ => sat_u(x as i128, es, st),
                };
                set_el(&mut out, es, base + i, v);
            }
            vset(st, rd, out);
            return true;
        }
        (0b10011, true) => {
            // SHLL/SHLL2: widen and shift left by the element size
            ok!(size != 3 && !scalar);
            let wes = es * 2;
            let half = if q { 64 / es } else { 0 };
            for i in 0..(64 / es) {
                set_el(&mut r, wes, i, el(a, es, half + i) << es);
            }
            vset(st, rd, r);
            return true;
        }
        (0b10110, false) => {
            // FCVTN: double -> single (size 1) into the low or high half
            ok!(size == 1 && !scalar);
            let mut out = if q { d & mask(64) } else { 0 };
            for i in 0..2 {
                set_el(&mut out, 32, i + if q { 2 } else { 0 }, fcvt(Fw::D, Fw::S, el(a, 64, i)));
            }
            vset(st, rd, out);
            return true;
        }
        (0b10111, false) => {
            // FCVTL: single -> double from the low or high half
            ok!(size == 1 && !scalar);
            for i in 0..2 {
                set_el(&mut r, 64, i, fcvt(Fw::S, Fw::D, el(a, 32, i + if q { 2 } else { 0 })));
            }
            vset(st, rd, r);
            return true;
        }
        _ => {}
    }
    let is_fp = matches!(opcode, 0b01100..=0b01111) && hi || matches!(opcode, 0b11000..=0b11111);
    if is_fp {
        if fpw == Fw::D && !q {
            return false;
        }
        let all = umax_of(fes);
        let rnd = |op: u32, hi: bool| -> Option<Round> {
            Some(match (op & 1, hi) {
                (0, false) => Round::TiesEven,
                (0, true) => Round::Ceil,
                (1, false) => Round::Floor,
                (1, true) => Round::Zero,
                _ => return None,
            })
        };
        // validate
        let valid = match (opcode, u, hi) {
            (0b11000, true, true) => false,
            (0b11000, _, _) | (0b11001, _, _) => !scalar, // FRINT* (N, M / P, Z), A, I, X
            (0b11010, _, _) | (0b11011, _, _) => true,     // FCVT{N,M,P,Z}{S,U}
            (0b11100, _, false) => true,                   // FCVTA{S,U}
            (0b11101, _, false) => true,                   // SCVTF/UCVTF
            (0b01100, _, true) | (0b01101, _, true) | (0b01110, false, true) => true,
            (0b01111, _, true) => !scalar, // FABS/FNEG
            (0b11111, true, true) => !scalar, // FSQRT
            _ => false,
        };
        ok!(valid);
        for i in 0..fp_n {
            let x = el(a, fes, i);
            let v = match (opcode, u, hi) {
                (0b11000, false, _) | (0b11001, false, _) => frint(fpw, x, rnd(opcode, hi).unwrap()),
                (0b11000, true, false) => frint(fpw, x, Round::TiesAway),
                (0b11001, true, false) => frint(fpw, x, fpcr_round(st)), // FRINTX
                (0b11001, true, true) => frint(fpw, x, fpcr_round(st)),  // FRINTI
                (0b11000, true, true) => return false,
                (0b11010, s, _) | (0b11011, s, _) => f2i(fpw, x, rnd(opcode, hi).unwrap(), 0, fes, s),
                (0b11100, s, false) => f2i(fpw, x, Round::TiesAway, 0, fes, s),
                (0b11101, s, false) => i2f(fpw, if s { x } else { sx(x, fes) as u64 }, !s, 0),
                (0b01100, false, true) => if fcmp(fpw, x, 0) == 0b0010 { all } else { 0 },
                (0b01100, true, true) => if matches!(fcmp(fpw, x, 0), 0b0010 | 0b0110) { all } else { 0 },
                (0b01101, false, true) => if fcmp(fpw, x, 0) == 0b0110 { all } else { 0 },
                (0b01101, true, true) => if matches!(fcmp(fpw, x, 0), 0b1000 | 0b0110) { all } else { 0 },
                (0b01110, false, true) => if fcmp(fpw, x, 0) == 0b1000 { all } else { 0 },
                (0b01111, false, true) => x & !fpw.sign(),
                (0b01111, true, true) => x ^ fpw.sign(),
                (0b11111, true, true) => fun1(fpw, x, f64::sqrt, f32::sqrt),
                _ => return false,
            };
            set_el(&mut r, fes, i, v);
        }
        vset_q(st, rd, r, q && !scalar);
        return true;
    }
    match (opcode, u) {
        (0b00000, false) => {
            ok!(size != 3 && !scalar);
            for i in 0..n {
                let g = 64 / es; // elements per 64-bit group
                set_el(&mut r, es, i, el(a, es, (i / g) * g + (g - 1 - i % g)));
            }
        }
        (0b00000, true) | (0b00001, false) => {
            // REV32 (U=1), REV16 (U=0)
            let gbits = if opcode == 0 { 32 } else { 16 };
            ok!(es < gbits && !scalar);
            let g = gbits / es;
            for i in 0..n {
                set_el(&mut r, es, i, el(a, es, (i / g) * g + (g - 1 - i % g)));
            }
        }
        (0b00010, s) | (0b00110, s) => {
            // SADDLP/UADDLP, SADALP/UADALP
            ok!(size != 3 && !scalar);
            let wes = es * 2;
            for i in 0..(n / 2) {
                let (x, y) = (el(a, es, 2 * i), el(a, es, 2 * i + 1));
                let sum = if s { x as i128 + y as i128 } else { sx(x, es) as i128 + sx(y, es) as i128 };
                let acc = if opcode == 0b00110 { el(d, wes, i) as i128 } else { 0 };
                set_el(&mut r, wes, i, (sum + acc) as u64);
            }
        }
        (0b00100, s) => {
            ok!(size != 3 && !scalar);
            for i in 0..n {
                let x = el(a, es, i);
                let v = if s {
                    (x << (64 - es)).leading_zeros().min(es) as u64
                } else {
                    let y = sx(x, es);
                    let t = (y ^ (y >> 63)) as u64;
                    ((t << (64 - es)).leading_zeros().min(es) - 1) as u64
                };
                set_el(&mut r, es, i, v);
            }
        }
        (0b00101, false) => {
            ok!(size == 0 && !scalar);
            for i in 0..n {
                set_el(&mut r, 8, i, el(a, 8, i).count_ones() as u64);
            }
        }
        (0b00101, true) => {
            // NOT (size 0), RBIT (size 1)
            ok!(size <= 1 && !scalar);
            for i in 0..(n * es / 8) {
                let x = el(a, 8, i) as u8;
                set_el(&mut r, 8, i, if size == 0 { !x } else { x.reverse_bits() } as u64);
            }
        }
        (0b01000, _) | (0b01001, _) | (0b01010, false) => {
            ok!(!(scalar && size != 3) && !(size == 3 && !q));
            for i in 0..n {
                let x = sx(el(a, es, i), es);
                let t = match (opcode, u) {
                    (0b01000, false) => x > 0,
                    (0b01000, true) => x >= 0,
                    (0b01001, false) => x == 0,
                    (0b01001, true) => x <= 0,
                    _ => x < 0,
                };
                set_el(&mut r, es, i, if t { umax_of(es) } else { 0 });
            }
        }
        (0b01011, s) => {
            // ABS / NEG
            ok!(!(scalar && size != 3) && !(size == 3 && !q));
            for i in 0..n {
                let x = el(a, es, i);
                let v = if s { 0u64.wrapping_sub(x) } else { (sx(x, es).wrapping_abs()) as u64 };
                set_el(&mut r, es, i, v & umax_of(es));
            }
        }
        (0b00111, s) => {
            // SQABS / SQNEG
            ok!(!(size == 3 && !q));
            for i in 0..n {
                let x = sx(el(a, es, i), es) as i128;
                set_el(&mut r, es, i, sat_s(if s { -x } else { x.abs() }, es, st));
            }
        }
        _ => return false,
    }
    vset_q(st, rd, r, q && !scalar);
    true
}

/// Advanced SIMD across lanes.
fn across(st: &mut CpuState, w: u32, run: bool) -> bool {
    let q = bit(w, 30);
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    let opcode = bits(w, 16, 12);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    let es = 8u32 << size;
    let a = vget(st, rn);
    if opcode == 0b01100 || opcode == 0b01111 {
        // FMAXNMV/FMINNMV, FMAXV/FMINV (single precision, Q=1)
        if !u || size & 1 == 1 || !q {
            return false;
        }
        if !run {
            return true;
        }
        let op = match (opcode, size >> 1) {
            (0b01100, 0) => FOp::MaxNm,
            (0b01100, _) => FOp::MinNm,
            (_, 0) => FOp::Max,
            _ => FOp::Min,
        };
        let x = fbin(op, Fw::S, el(a, 32, 0), el(a, 32, 1));
        let y = fbin(op, Fw::S, el(a, 32, 2), el(a, 32, 3));
        fset(st, rd, Fw::S, fbin(op, Fw::S, x, y));
        return true;
    }
    if size == 3 || (size == 2 && !q) || !matches!(opcode, 0b00011 | 0b01010 | 0b11010 | 0b11011) || (opcode == 0b11011 && u) {
        return false;
    }
    if !run {
        return true;
    }
    let n = (if q { 128 } else { 64 }) / es;
    let v: u64 = match (opcode, u) {
        (0b00011, false) => (0..n).map(|i| sx(el(a, es, i), es)).sum::<i64>() as u64 & umax_of(es * 2),
        (0b00011, true) => (0..n).map(|i| el(a, es, i)).sum::<u64>(),
        (0b01010, false) => (0..n).map(|i| sx(el(a, es, i), es)).max().unwrap() as u64 & umax_of(es),
        (0b01010, true) => (0..n).map(|i| el(a, es, i)).max().unwrap(),
        (0b11010, false) => (0..n).map(|i| sx(el(a, es, i), es)).min().unwrap() as u64 & umax_of(es),
        (0b11010, true) => (0..n).map(|i| el(a, es, i)).min().unwrap(),
        _ => (0..n).fold(0u64, |s, i| s.wrapping_add(el(a, es, i))) & umax_of(es),
    };
    vset(st, rd, v as u128);
    true
}

/// Scalar pairwise: ADDP Dd, Vn.2D; FADDP/FMAXP/FMINP/FMAXNMP/FMINNMP scalar.
fn scalar_pairwise(st: &mut CpuState, w: u32, run: bool) -> bool {
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    let opcode = bits(w, 16, 12);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    let a = vget(st, rn);
    if !u {
        if opcode != 0b11011 || size != 3 {
            return false;
        }
        if run {
            vset(st, rd, el(a, 64, 0).wrapping_add(el(a, 64, 1)) as u128);
        }
        return true;
    }
    let fw = if size & 1 == 1 { Fw::D } else { Fw::S };
    let op = match (opcode, size >> 1) {
        (0b01100, 0) => FOp::MaxNm,
        (0b01100, _) => FOp::MinNm,
        (0b01101, 0) => FOp::Add,
        (0b01111, 0) => FOp::Max,
        (0b01111, _) => FOp::Min,
        _ => return false,
    };
    if run {
        let es = fw.bits();
        fset(st, rd, fw, fbin(op, fw, el(a, es, 0), el(a, es, 1)));
    }
    true
}

/// Shift by immediate (vector and scalar).
fn shift_imm(st: &mut CpuState, w: u32, run: bool, scalar: bool) -> bool {
    let q = bit(w, 30) || scalar;
    let u = bit(w, 29);
    let immh = bits(w, 22, 19);
    let immb = bits(w, 18, 16);
    let opcode = bits(w, 15, 11);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    if immh == 0 {
        return false;
    }
    let hsb = 31 - immh.leading_zeros(); // 0..3
    let es = 8u32 << hsb;
    let immhb = (immh << 3) | immb;
    let shr = 2 * es - immhb; // right shift amount
    let shl = immhb - es; // left shift amount
    let narrow = matches!(opcode, 0b10000 | 0b10001 | 0b10010 | 0b10011);
    let long = opcode == 0b10100;
    if (narrow || long) && (hsb == 3 || scalar) {
        return false;
    }
    if !(narrow || long) && hsb == 3 && !q {
        return false;
    }
    if scalar && hsb != 3 && !matches!(opcode, 0b11100 | 0b11111 | 0b01110) {
        return false;
    }
    let a = vget(st, rn);
    let d = vget(st, rd);
    let mut r = 0u128;
    let valid = match (opcode, u) {
        (0b00000, _) | (0b00010, _) | (0b00100, _) | (0b00110, _) | (0b01000, true) | (0b01010, _) => true,
        (0b10000, _) | (0b10001, _) | (0b10100, _) => true,
        (0b10010, _) | (0b10011, _) => true,
        (0b11100, _) | (0b11111, _) => hsb >= 2,
        (0b01110, _) | (0b01100, true) => true,
        _ => false,
    };
    if !valid {
        return false;
    }
    if !run {
        return true;
    }
    let m = umax_of(es);
    let n = if scalar { 1 } else { (if q { 128 } else { 64 }) / es };
    let sh_right = |x: u64, s: u32, signed: bool, round: bool| -> u64 {
        let v: i128 = if signed { sx(x, es) as i128 } else { x as i128 };
        let add = if round { 1i128 << (s - 1) } else { 0 };
        (((v + add) >> s) as u64) & m
    };
    match opcode {
        0b10000 | 0b10001 | 0b10010 | 0b10011 => {
            // SHRN/RSHRN (u=0), SQSHRUN/SQRSHRUN (u=1, 1000x), SQSHRN/UQSHRN (1001x)
            let wes = es * 2;
            let shr = 2 * es - immhb;
            let mut out = if q { d & mask(64) } else { 0 };
            let base = if q { 64 / es } else { 0 };
            let round = opcode & 1 == 1;
            for i in 0..(64 / es) {
                let x = el(a, wes, i);
                let v: i128 = if opcode <= 0b10001 && u || opcode >= 0b10010 && !u { sx(x, wes) as i128 } else { x as i128 };
                let add = if round { 1i128 << (shr - 1) } else { 0 };
                let s = (v + add) >> shr;
                let res = match (opcode, u) {
                    (0b10000, false) | (0b10001, false) => (s as u64) & m,
                    (0b10000, true) | (0b10001, true) => sat_u(s, es, st),
                    (_, false) => sat_s(s, es, st) & m,
                    (_, true) => sat_u(s, es, st),
                };
                set_el(&mut out, es, base + i, res);
            }
            vset(st, rd, out);
            return true;
        }
        0b10100 => {
            let wes = es * 2;
            let half = if q { 64 / es } else { 0 };
            for i in 0..(64 / es) {
                let x = el(a, es, half + i);
                let v = if u { x } else { sx(x, es) as u64 };
                set_el(&mut r, wes, i, (v << shl) & umax_of(wes));
            }
            vset(st, rd, r);
            return true;
        }
        0b11100 | 0b11111 => {
            let fw = if hsb == 3 { Fw::D } else { Fw::S };
            let fbits = shr;
            for i in 0..n {
                let x = el(a, es, i);
                let v = if opcode == 0b11100 {
                    i2f(fw, if u { x } else { sx(x, es) as u64 }, !u, fbits)
                } else {
                    f2i(fw, x, Round::Zero, fbits, es, u)
                };
                set_el(&mut r, es, i, v);
            }
            vset_q(st, rd, r, q && !scalar);
            return true;
        }
        _ => {}
    }
    for i in 0..n {
        let x = el(a, es, i);
        let dv = el(d, es, i);
        let v = match (opcode, u) {
            (0b00000, s) => sh_right(x, shr, !s, false),
            (0b00010, s) => dv.wrapping_add(sh_right(x, shr, !s, false)) & m,
            (0b00100, s) => sh_right(x, shr, !s, true),
            (0b00110, s) => dv.wrapping_add(sh_right(x, shr, !s, true)) & m,
            (0b01000, true) => {
                // SRI
                let mk = if shr >= es { 0 } else { m >> shr };
                (dv & !mk) | (if shr >= es { 0 } else { x >> shr })
            }
            (0b01010, false) => (x << shl) & m,
            (0b01010, true) => {
                // SLI
                let mk = (m << shl) & m;
                (dv & !mk) | ((x << shl) & m)
            }
            (0b01110, s) => {
                // SQSHL / UQSHL (immediate)
                if s {
                    sat_u((x as i128) << shl, es, st)
                } else {
                    sat_s((sx(x, es) as i128) << shl, es, st) & m
                }
            }
            (0b01100, true) => sat_u((sx(x, es) as i128) << shl, es, st), // SQSHLU
            _ => return false,
        };
        set_el(&mut r, es, i, v);
    }
    vset_q(st, rd, r, q && !scalar);
    true
}

/// Vector x indexed element (MUL/MLA/MLS/SMULL/UMULL/.../FMUL/FMLA/FMLS by element), vector
/// and scalar.
fn indexed(st: &mut CpuState, w: u32, run: bool, scalar: bool) -> bool {
    let q = bit(w, 30) || scalar;
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    let l = bits(w, 21, 21);
    let m_bit = bits(w, 20, 20);
    let rm4 = bits(w, 19, 16);
    let opcode = bits(w, 15, 12);
    let h = bits(w, 11, 11);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    let fp = matches!(opcode, 0b0001 | 0b0101 | 0b1001) && !u;
    if fp {
        // FMLA (0001), FMLS (0101), FMUL (1001, u=0); FMULX (1001, u=1) not handled
        let (fw, index, rm) = match size {
            2 => (Fw::S, (h << 1) | l, (m_bit << 4) | rm4),
            3 => {
                if l != 0 || !q {
                    return false;
                }
                (Fw::D, h, (m_bit << 4) | rm4)
            }
            _ => return false,
        };
        if !run {
            return true;
        }
        let es = fw.bits();
        let e = el(vget(st, rm), es, index);
        let (a, d) = (vget(st, rn), vget(st, rd));
        let n = if scalar { 1 } else { (if q { 128 } else { 64 }) / es };
        let mut r = 0u128;
        for i in 0..n {
            let x = el(a, es, i);
            let v = match opcode {
                0b0001 => fmuladd(fw, el(d, es, i), x, e),
                0b0101 => fmuladd(fw, el(d, es, i), x ^ fw.sign(), e),
                _ => fbin(FOp::Mul, fw, x, e),
            };
            set_el(&mut r, es, i, v);
        }
        vset_q(st, rd, r, q && !scalar);
        return true;
    }
    let (index, rm) = match size {
        1 => ((h << 2) | (l << 1) | m_bit, rm4),
        2 => ((h << 1) | l, (m_bit << 4) | rm4),
        _ => return false,
    };
    if matches!(opcode, 0b1100 | 0b1101) && !u {
        // SQDMULH / SQRDMULH (by element), vector and scalar
        if !run {
            return true;
        }
        let es = 8u32 << size;
        let e = sx(el(vget(st, rm), es, index), es) as i128;
        let a = vget(st, rn);
        let n = if scalar { 1 } else { (if q { 128 } else { 64 }) / es };
        let mut r = 0u128;
        for i in 0..n {
            let p = 2 * sx(el(a, es, i), es) as i128 * e + if opcode == 0b1101 { 1i128 << (es - 1) } else { 0 };
            let v = sat_s(p >> es, es, st) & umax_of(es);
            set_el(&mut r, es, i, v);
        }
        vset_q(st, rd, r, q && !scalar);
        return true;
    }
    if scalar {
        return false;
    }
    let es = 8u32 << size;
    let long = matches!(opcode, 0b0010 | 0b0110 | 0b1010);
    let ok = match (opcode, u) {
        (0b1000, false) | (0b0000, true) | (0b0100, true) => true, // MUL, MLA, MLS
        (0b0010, _) | (0b0110, _) | (0b1010, _) => true,           // [SU]MLAL, [SU]MLSL, [SU]MULL
        _ => false,
    };
    if !ok || !run {
        return ok;
    }
    let e = el(vget(st, rm), es, index);
    let (a, d) = (vget(st, rn), vget(st, rd));
    let mut r = 0u128;
    if long {
        let wes = es * 2;
        let half = if q { 64 / es } else { 0 };
        for i in 0..(64 / es) {
            let x = el(a, es, half + i);
            let p: i128 = if u { x as i128 * e as i128 } else { sx(x, es) as i128 * sx(e, es) as i128 };
            let acc = el(d, wes, i) as i128;
            let v = match opcode {
                0b0010 => acc + p,
                0b0110 => acc - p,
                _ => p,
            };
            set_el(&mut r, wes, i, v as u64);
        }
        vset(st, rd, r);
        return true;
    }
    let n = (if q { 128 } else { 64 }) / es;
    for i in 0..n {
        let p = el(a, es, i).wrapping_mul(e);
        let v = match (opcode, u) {
            (0b1000, false) => p,
            (0b0000, true) => el(d, es, i).wrapping_add(p),
            _ => el(d, es, i).wrapping_sub(p),
        };
        set_el(&mut r, es, i, v & umax_of(es));
    }
    vset_q(st, rd, r, q);
    true
}

fn permute(st: &mut CpuState, w: u32, run: bool) -> bool {
    let q = bit(w, 30);
    let size = bits(w, 23, 22);
    let rm = bits(w, 20, 16);
    let opcode = bits(w, 14, 12);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    if (size == 3 && !q) || !matches!(opcode, 1 | 2 | 3 | 5 | 6 | 7) {
        return false;
    }
    if !run {
        return true;
    }
    let es = 8u32 << size;
    let n = (if q { 128 } else { 64 }) / es;
    let (a, b) = (vget(st, rn), vget(st, rm));
    let part = (opcode >> 2) & 1;
    let mut r = 0u128;
    for i in 0..n {
        let v = match opcode & 3 {
            1 => {
                // UZP
                let j = 2 * i + part;
                if j < n {
                    el(a, es, j)
                } else {
                    el(b, es, j - n)
                }
            }
            2 => {
                // TRN
                let p = i / 2;
                if i % 2 == 0 {
                    el(a, es, 2 * p + part)
                } else {
                    el(b, es, 2 * p + part)
                }
            }
            _ => {
                // ZIP
                let base = part * n / 2;
                if i % 2 == 0 {
                    el(a, es, base + i / 2)
                } else {
                    el(b, es, base + i / 2)
                }
            }
        };
        set_el(&mut r, es, i, v);
    }
    vset_q(st, rd, r, q);
    true
}

fn ext(st: &mut CpuState, w: u32, run: bool) -> bool {
    let q = bit(w, 30);
    let imm4 = bits(w, 14, 11);
    if !q && imm4 >= 8 {
        return false;
    }
    if !run {
        return true;
    }
    let (rm, rn, rd) = (bits(w, 20, 16), bits(w, 9, 5), bits(w, 4, 0));
    let (a, b) = (vget(st, rn), vget(st, rm));
    let r = if q {
        if imm4 == 0 {
            a
        } else {
            (a >> (8 * imm4)) | (b << (128 - 8 * imm4))
        }
    } else {
        let cat = (a & mask(64)) | ((b & mask(64)) << 64);
        (cat >> (8 * imm4)) & mask(64)
    };
    vset_q(st, rd, r, q);
    true
}

fn tbl(st: &mut CpuState, w: u32, run: bool) -> bool {
    if !run {
        return true;
    }
    let q = bit(w, 30);
    let rm = bits(w, 20, 16);
    let len = bits(w, 14, 13) + 1;
    let tbx = bit(w, 12);
    let rn = bits(w, 9, 5);
    let rd = bits(w, 4, 0);
    let mut table = [0u8; 64];
    for k in 0..len {
        let v = vget(st, (rn + k) % 32);
        table[(16 * k) as usize..(16 * k + 16) as usize].copy_from_slice(&v.to_le_bytes());
    }
    let idx = vget(st, rm);
    let d = vget(st, rd);
    let mut r = 0u128;
    for i in 0..(if q { 16 } else { 8 }) {
        let j = el(idx, 8, i) as usize;
        let v = if j < 16 * len as usize { table[j] as u64 } else if tbx { el(d, 8, i) } else { 0 };
        set_el(&mut r, 8, i, v);
    }
    vset_q(st, rd, r, q);
    true
}

/// DUP (element), scalar form: MOV Vd, Vn.T[index]
fn scalar_dup(st: &mut CpuState, w: u32, run: bool) -> bool {
    let imm5 = bits(w, 20, 16);
    let size = imm5.trailing_zeros();
    if size > 3 {
        return false;
    }
    if run {
        let es = 8 << size;
        let v = el(vget(st, bits(w, 9, 5)), es, imm5 >> (size + 1));
        vset(st, bits(w, 4, 0), v as u128);
    }
    true
}

/// CRC32B/H/W/X and CRC32CB/H/W/X (general registers).
fn crc32(st: &mut CpuState, w: u32, run: bool) -> bool {
    let sf = bit(w, 31);
    let sz = bits(w, 11, 10);
    if (sz == 3) != sf {
        return false;
    }
    if !run {
        return true;
    }
    let poly: u32 = if bit(w, 12) { 0x82f6_3b78 } else { 0xedb8_8320 };
    let mut crc = xget(st, bits(w, 9, 5)) as u32;
    let data = xget(st, bits(w, 20, 16));
    for k in 0..(8u32 << sz) {
        let b = ((data >> k) as u32 ^ crc) & 1;
        crc = (crc >> 1) ^ if b == 1 { poly } else { 0 };
    }
    xset(st, bits(w, 4, 0), crc as u64);
    true
}

/// Execute (run = true) or just check (run = false) one SIMD/FP instruction (or one of the
/// few other instructions handled by the interpreter: CRC32).
pub fn exec(st: &mut CpuState, w: u32, run: bool) -> bool {
    if w & 0x7fe0_e000 == 0x1ac0_4000 {
        return crc32(st, w, run);
    }
    if crate::a64::crypto::exec(st, w, run) {
        return true;
    }
    if let Some(r) = fp_scalar(st, w, run) {
        return r;
    }
    if w & 0xbfbf_0000 == 0x0c00_0000 || w & 0xbfa0_0000 == 0x0c80_0000 {
        return ldst_multiple(st, w, run);
    }
    if w & 0xbf9f_0000 == 0x0d00_0000 || w & 0xbf80_0000 == 0x0d80_0000 {
        return ldst_single(st, w, run);
    }
    if w & 0x9f20_0400 == 0x0e20_0400 {
        return three_same(st, w, run, false);
    }
    if w & 0xdf20_0400 == 0x5e20_0400 {
        return three_same(st, w, run, true);
    }
    if w & 0x9f3e_0c00 == 0x0e20_0800 {
        return two_misc(st, w, run, false);
    }
    if w & 0xdf3e_0c00 == 0x5e20_0800 {
        return two_misc(st, w, run, true);
    }
    if w & 0x9f3e_0c00 == 0x0e30_0800 {
        return across(st, w, run);
    }
    if w & 0xdf3e_0c00 == 0x5e30_0800 {
        return scalar_pairwise(st, w, run);
    }
    if w & 0x9f20_0c00 == 0x0e20_0000 {
        return three_diff(st, w, run);
    }
    if w & 0x9f80_0400 == 0x0f00_0400 && bits(w, 22, 19) != 0 {
        return shift_imm(st, w, run, false);
    }
    if w & 0xdf80_0400 == 0x5f00_0400 && bits(w, 22, 19) != 0 {
        return shift_imm(st, w, run, true);
    }
    if w & 0x9f00_0400 == 0x0f00_0000 {
        return indexed(st, w, run, false);
    }
    if w & 0xdf00_0400 == 0x5f00_0000 {
        return indexed(st, w, run, true);
    }
    if w & 0xbf20_8c00 == 0x0e00_0800 {
        return permute(st, w, run);
    }
    if w & 0xbfe0_8400 == 0x2e00_0000 {
        return ext(st, w, run);
    }
    if w & 0xbfe0_8c00 == 0x0e00_0000 {
        return tbl(st, w, run);
    }
    if w & 0xffe0_fc00 == 0x5e00_0400 {
        return scalar_dup(st, w, run);
    }
    false
}

/// Count interpreted instructions by encoding (for --stats).
pub static PROFILE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static COUNTS: std::sync::Mutex<Option<std::collections::HashMap<u32, u64>>> = std::sync::Mutex::new(None);

fn profile_record(w: u32) {
    let mut g = COUNTS.lock().unwrap();
    *g.get_or_insert_with(Default::default).entry(w).or_default() += 1;
}

/// The most executed interpreted instruction words.
pub fn profile_top(n: usize) -> Vec<(u32, u64)> {
    let g = COUNTS.lock().unwrap();
    let mut v: Vec<(u32, u64)> = g.as_ref().map(|m| m.iter().map(|(&k, &c)| (k, c)).collect()).unwrap_or_default();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.truncate(n);
    v
}

/// Is the instruction handled by the interpreter?
pub fn supported(w: u32) -> bool {
    // (exec does not touch the state when only checking: one scratch state per thread)
    thread_local! {
        static DUMMY: std::cell::RefCell<CpuState> = std::cell::RefCell::new(CpuState::new());
    }
    DUMMY.with(|d| exec(&mut d.borrow_mut(), w, false))
}

/// The helper translated code calls: interpret one instruction. Returns the state pointer
/// (translated code keeps it in a0).
///
/// # Safety
/// `st` must point to the live guest state; the instruction's memory accesses must be valid.
pub unsafe extern "C" fn helper(st: *mut CpuState, w: u32, pc: u64) -> *mut CpuState {
    let s = &mut *st;
    if PROFILE.load(std::sync::atomic::Ordering::Relaxed) {
        profile_record(w);
    }
    s.pc = pc; // for fault reports
    exec(s, w, true);
    st
}
