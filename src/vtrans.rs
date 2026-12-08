//! Advanced SIMD instructions translated to scalar RV64 code (there is no vector extension
//! on the target): each 128-bit register is processed as two 64-bit halves with SWAR
//! ("SIMD within a register") arithmetic, using Zbb where it helps (orc.b, rev8, min/max).
//!
//! These are the instructions Claude Code (Bun, JavaScriptCore, the C library's string
//! functions) executes most; everything else in the SIMD/FP space still goes to the
//! interpreter (`a64::simd`). `Tr::simd_native` emits nothing and returns false for an
//! encoding it does not handle. The semantics follow the A64 pseudocode exactly; the
//! differential tests run the same random encodings through both paths.
//!
//! Lane arithmetic on a 64-bit half (lanes of `es` bits, H = the lanes' top bits):
//! - add: ((a & ~H) + (b & ~H)) ^ ((a ^ b) & H); sub: ((a | H) - (b & ~H)) ^ (~(a ^ b) & H)
//! - lane != 0, as the top bit: (((x & ~H) + ~H) | x) & H; a top bit t widens to the whole
//!   lane as (t - (t >> (es - 1))) | t
//! - unsigned a > b: the borrow out of b - a, ((a & ~b) | (~(a ^ b) & (b - a))) & H; signed:
//!   the same with both operands' sign bits flipped.

use crate::a64::decode::{R, SP};
use crate::rv::asm::{Reg, ZERO};
use crate::state::*;
use crate::translate::{Rd, Tr};

const A0: Reg = crate::rv::asm::A0;
const STATE: Reg = A0;
/// Scratch slots in `CpuState::consts` for results computed before the destination may be
/// written.
const VTMP0: i32 = OFF_CONSTS + 14 * 8;

fn bits(x: u32, hi: u32, lo: u32) -> u32 {
    (x >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

/// `v` repeated in every `es`-bit lane of 64 bits.
fn rep(es: u32, v: u64) -> u64 {
    if es >= 64 {
        return v;
    }
    let v = v & ((1u64 << es) - 1);
    let mut r = 0u64;
    let mut k = 0;
    while k < 64 {
        r |= v << k;
        k += es;
    }
    r
}

fn low_mask(k: u32) -> u64 {
    if k >= 64 {
        u64::MAX
    } else {
        (1u64 << k) - 1
    }
}

fn sign_k(es: u32) -> usize {
    match es {
        8 => 0,
        16 => 1,
        32 => 2,
        _ => 3,
    }
}

impl Tr {
    fn vl(&mut self, n: R, h: i32) -> Reg {
        let t = self.t();
        self.a.ld(t, STATE, Self::vreg_off(n) + 8 * h);
        t
    }

    fn vs(&mut self, d: R, h: i32, r: Reg) {
        self.a.sd(r, STATE, Self::vreg_off(d) + 8 * h);
    }

    /// A constant in a new temporary (from the table in CpuState when it is there).
    fn kc(&mut self, v: u64) -> Reg {
        let t = self.t();
        if let Some(k) = CONSTS[..14].iter().position(|&c| c == v) {
            self.a.ld(t, STATE, OFF_CONSTS + 8 * k as i32);
        } else {
            self.a.li(t, v as i64);
        }
        t
    }

    /// `v` in every `es`-bit lane.
    fn lanes(&mut self, es: u32, v: u64) -> Reg {
        let full = rep(es, v);
        if (full as i64) >= -2048 && (full as i64) < 2048 || CONSTS[..14].contains(&full) || es == 64 {
            return self.kc(full);
        }
        // small lane value times the lanes' ones: 3 instructions
        let t = self.t();
        let one = self.t();
        self.a.li(t, (v & low_mask(es)) as i64);
        self.a.ld(one, STATE, OFF_CONSTS + 8 * (K_ONES + sign_k(es)) as i32);
        self.a.mul(t, t, one);
        self.ntemp -= 1;
        t
    }

    fn hmask(&mut self, es: u32) -> Reg {
        let t = self.t();
        self.a.ld(t, STATE, OFF_CONSTS + 8 * sign_k(es) as i32);
        t
    }

    // The lane primitives write `d`, which must differ from the inputs; their scratch
    // temporaries are released on return.

    fn add_l(&mut self, es: u32, d: Reg, a: Reg, b: Reg) {
        if es == 64 {
            self.a.add(d, a, b);
            return;
        }
        let m = self.ntemp;
        let h = self.hmask(es);
        let y = self.t();
        self.a.andn(d, a, h);
        self.a.andn(y, b, h);
        self.a.add(d, d, y);
        self.a.xor(y, a, b);
        self.a.and(y, y, h);
        self.a.xor(d, d, y);
        self.ntemp = m;
    }

    fn sub_l(&mut self, es: u32, d: Reg, a: Reg, b: Reg) {
        if es == 64 {
            self.a.sub(d, a, b);
            return;
        }
        let m = self.ntemp;
        let h = self.hmask(es);
        let y = self.t();
        self.a.or(d, a, h);
        self.a.andn(y, b, h);
        self.a.sub(d, d, y);
        self.a.xnor(y, a, b);
        self.a.and(y, y, h);
        self.a.xor(d, d, y);
        self.ntemp = m;
    }

    /// d (holding only lane top bits) -> whole lanes.
    fn expand(&mut self, es: u32, d: Reg) {
        if es == 64 {
            self.a.srai(d, d, 63);
            return;
        }
        let m = self.ntemp;
        let y = self.t();
        self.a.srli(y, d, es - 1);
        self.a.sub(y, d, y);
        self.a.or(d, d, y);
        self.ntemp = m;
    }

    /// d = all ones in the lanes of x that are not zero.
    fn nz_l(&mut self, es: u32, d: Reg, x: Reg) {
        match es {
            8 => self.a.orc_b(d, x),
            64 => {
                self.a.snez(d, x);
                self.a.neg(d, d);
            }
            _ => {
                let m = self.ntemp;
                let h = self.hmask(es);
                let y = self.t();
                self.a.andn(d, x, h);
                self.a.not(y, h);
                self.a.add(d, d, y);
                self.a.or(d, d, x);
                self.a.and(d, d, h);
                self.ntemp = m;
                self.expand(es, d);
            }
        }
    }

    /// d = lanes where a > b (unsigned).
    fn gtu_l(&mut self, es: u32, d: Reg, a: Reg, b: Reg) {
        if es == 64 {
            self.a.sltu(d, b, a);
            self.a.neg(d, d);
            return;
        }
        let m = self.ntemp;
        let e = self.t();
        self.sub_l(es, e, b, a);
        let y = self.t();
        self.a.andn(d, a, b);
        self.a.xnor(y, b, a);
        self.a.and(y, y, e);
        self.a.or(d, d, y);
        let h = self.hmask(es);
        self.a.and(d, d, h);
        self.ntemp = m;
        self.expand(es, d);
    }

    /// d = lanes where a > b (signed).
    fn gts_l(&mut self, es: u32, d: Reg, a: Reg, b: Reg) {
        if es == 64 {
            self.a.slt(d, b, a);
            self.a.neg(d, d);
            return;
        }
        let m = self.ntemp;
        let a2 = self.t();
        let b2 = self.t();
        let h = self.hmask(es);
        self.a.xor(a2, a, h);
        self.a.xor(b2, b, h);
        self.ntemp -= 1;
        self.gtu_l(es, d, a2, b2);
        self.ntemp = m;
    }

    /// d = (a & mask) | (b & !mask)
    fn sel(&mut self, d: Reg, mask: Reg, a: Reg, b: Reg) {
        let m = self.ntemp;
        let y = self.t();
        self.a.and(d, a, mask);
        self.a.andn(y, b, mask);
        self.a.or(d, d, y);
        self.ntemp = m;
    }

    /// d = the low `es_out` bits of each 2*es_out-bit lane of x, packed into the low 32 bits.
    fn narrow(&mut self, es_out: u32, d: Reg, x: Reg) {
        let m = self.ntemp;
        match es_out {
            8 => {
                let k = self.kc(0x00ff_00ff_00ff_00ff);
                let y = self.t();
                self.a.and(d, x, k);
                self.a.srli(y, d, 8);
                self.a.or(d, d, y);
                self.a.ld(k, STATE, OFF_CONSTS + 8 * K_M16_32 as i32);
                self.a.and(d, d, k);
                self.a.srli(y, d, 16);
                self.a.or(d, d, y);
                self.a.zext_w(d, d);
            }
            16 => {
                let k = self.kc(0x0000_ffff_0000_ffff);
                let y = self.t();
                self.a.and(d, x, k);
                self.a.srli(y, d, 16);
                self.a.or(d, d, y);
                self.a.zext_w(d, d);
            }
            _ => self.a.zext_w(d, x),
        }
        self.ntemp = m;
    }

    /// d = the `es_in`-bit lanes in the low 32 bits of x, each zero-extended to 2*es_in bits.
    fn spread(&mut self, es_in: u32, d: Reg, x: Reg) {
        let m = self.ntemp;
        self.a.zext_w(d, x);
        if es_in <= 16 {
            let y = self.t();
            let k = self.kc(0x0000_ffff_0000_ffff);
            self.a.slli(y, d, 16);
            self.a.or(d, d, y);
            self.a.and(d, d, k);
            if es_in == 8 {
                self.a.ld(k, STATE, OFF_CONSTS + 8 * K_M8_16 as i32);
                self.a.slli(y, d, 8);
                self.a.or(d, d, y);
                self.a.and(d, d, k);
            }
        }
        self.ntemp = m;
    }

    /// Zero the upper half of V`d` when the operation was 64-bit.
    fn vupper(&mut self, d: R, q: bool) {
        if !q {
            self.vs(d, 1, ZERO);
        }
    }

    /// Translate the SIMD instruction `w` natively, if it is one of the handled forms.
    pub(crate) fn simd_native(&mut self, w: u32) -> bool {
        let save = self.ntemp;
        let ok = self.simd_try(w);
        self.ntemp = save;
        ok
    }

    fn simd_try(&mut self, w: u32) -> bool {
        let q = (w >> 30) & 1 == 1;
        let u = (w >> 29) & 1 == 1;
        let size = bits(w, 23, 22);
        let (rd, rn, rm) = ((w & 31) as R, ((w >> 5) & 31) as R, ((w >> 16) & 31) as R);
        if w & 0x9f20_0400 == 0x0e20_0400 {
            return self.three_same(w, q, u, size, rd, rn, rm);
        }
        if w & 0x9f3e_0c00 == 0x0e20_0800 {
            return self.two_misc(q, u, size, bits(w, 16, 12), rd, rn);
        }
        if w & 0x9f3e_0c00 == 0x0e30_0800 {
            return self.across(q, u, size, bits(w, 16, 12), rd, rn);
        }
        if w & 0xffff_fc00 == 0x5ef1_b800 {
            // ADDP Dd, Vn.2D
            let m = self.ntemp;
            let (a, b) = (self.vl(rn, 0), self.vl(rn, 1));
            self.a.add(a, a, b);
            self.vset(rd, a, ZERO);
            self.ntemp = m;
            return true;
        }
        if w & 0xbf20_8c00 == 0x0e00_0800 {
            return self.permute(q, size, bits(w, 14, 12), rd, rn, rm);
        }
        if w & 0xbfe0_8400 == 0x2e00_0000 {
            return self.ext(q, bits(w, 14, 11), rd, rn, rm);
        }
        if w & 0xbfe0_8c00 == 0x0e00_0000 {
            return self.tbl(q, bits(w, 14, 13) + 1, (w >> 12) & 1 == 1, rd, rn, rm);
        }
        if w & 0x9f80_0400 == 0x0f00_0400 && bits(w, 22, 19) != 0 {
            return self.shift_imm(q, u, bits(w, 22, 16), bits(w, 15, 11), rd, rn);
        }
        if w & 0xffe0_fc00 == 0x5e00_0400 {
            // DUP (scalar, element): MOV Bd/Hd/Sd/Dd, Vn.T[i]
            let imm5 = bits(w, 20, 16);
            let sz = imm5.trailing_zeros();
            if sz > 3 {
                return false;
            }
            let idx = (imm5 >> (sz + 1)) as i32;
            let t = self.t();
            self.a.load(sz, false, t, STATE, Self::vreg_off(rn) + (idx << sz));
            self.vset(rd, t, ZERO);
            return true;
        }
        if w & 0xbfbf_0000 == 0x0c00_0000 || w & 0xbfa0_0000 == 0x0c80_0000 {
            return self.ldst_multiple(w, q, rd, rn, rm);
        }
        if w & 0xbf9f_0000 == 0x0d00_0000 || w & 0xbf80_0000 == 0x0d80_0000 {
            return self.ldst_single(w, q, bits(w, 11, 10), rd, rn, rm);
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn three_same(&mut self, w: u32, q: bool, u: bool, size: u32, rd: R, rn: R, rm: R) -> bool {
        let opc = bits(w, 15, 11);
        let es = 8u32 << size;
        if size == 3 && !q && opc != 3 {
            return false;
        }
        match (u, opc) {
            (_, 16) | (_, 17) | (_, 6) | (_, 7) => {}
            (_, 12) | (_, 13) if size < 3 => {}
            (false, 19) if size == 2 => {}
            (_, 20) | (_, 21) if size < 3 => return self.pairwise(q, u, opc, es, rd, rn, rm),
            (false, 23) => return self.pairwise(q, u, opc, es, rd, rn, rm),
            _ => return false,
        }
        for h in 0..if q { 2 } else { 1 } {
            let m = self.ntemp;
            let a = self.vl(rn, h);
            let b = self.vl(rm, h);
            let d = self.t();
            match (u, opc) {
                (false, 16) => self.add_l(es, d, a, b),
                (true, 16) => self.sub_l(es, d, a, b),
                (true, 17) | (false, 17) => {
                    // CMEQ / CMTST
                    let e = self.t();
                    if u {
                        self.a.xor(e, a, b);
                        self.nz_l(es, d, e);
                        self.a.not(d, d);
                    } else {
                        self.a.and(e, a, b);
                        self.nz_l(es, d, e);
                    }
                }
                (true, 6) => self.gtu_l(es, d, a, b),
                (false, 6) => self.gts_l(es, d, a, b),
                (true, 7) => {
                    self.gtu_l(es, d, b, a);
                    self.a.not(d, d);
                }
                (false, 7) => {
                    self.gts_l(es, d, b, a);
                    self.a.not(d, d);
                }
                (_, 12) | (_, 13) => {
                    // UMAX/SMAX (12), UMIN/SMIN (13)
                    let e = self.t();
                    if u {
                        self.gtu_l(es, e, a, b);
                    } else {
                        self.gts_l(es, e, a, b);
                    }
                    if opc == 12 {
                        self.sel(d, e, a, b);
                    } else {
                        self.sel(d, e, b, a);
                    }
                }
                (false, 19) => {
                    // MUL .2s/.4s
                    let (x, y) = (self.t(), self.t());
                    self.a.mulw(d, a, b);
                    self.a.zext_w(d, d);
                    self.a.srli(x, a, 32);
                    self.a.srli(y, b, 32);
                    self.a.mulw(x, x, y);
                    self.a.slli(x, x, 32);
                    self.a.or(d, d, x);
                }
                _ => unreachable!(),
            }
            self.vs(rd, h, d);
            self.ntemp = m;
        }
        self.vupper(rd, q);
        true
    }

    /// One 64-bit half of a pairwise operation: the results of its lane pairs, packed into
    /// the low 32 bits of `d` (for 64-bit lanes: the single result).
    fn pair_half(&mut self, u: bool, opc: u32, es: u32, d: Reg, x: Reg) {
        let m = self.ntemp;
        if es == 64 {
            unreachable!();
        }
        if es == 32 {
            let o = self.t();
            self.a.srli(o, x, 32);
            let e = self.t();
            match (u, opc) {
                (_, 23) => {
                    self.a.add(d, x, o);
                    self.a.zext_w(d, d);
                }
                (true, 20) => {
                    self.a.zext_w(e, x);
                    self.a.maxu(d, e, o);
                }
                (true, 21) => {
                    self.a.zext_w(e, x);
                    self.a.minu(d, e, o);
                }
                (false, 20) | (false, 21) => {
                    self.a.sext_w(e, x);
                    self.a.sext_w(o, o);
                    if opc == 20 {
                        self.a.max(d, e, o);
                    } else {
                        self.a.min(d, e, o);
                    }
                    self.a.zext_w(d, d);
                }
                _ => unreachable!(),
            }
            self.ntemp = m;
            return;
        }
        // even and odd lanes as 2*es-bit lanes
        let (ev, od) = (self.t(), self.t());
        let mut src = x;
        if !u && opc != 23 {
            // signed max/min: flip the sign bits to compare unsigned
            let h = self.hmask(es);
            self.a.xor(ev, x, h);
            self.ntemp -= 1;
            src = ev;
        }
        let k = self.kc(if es == 8 { 0x00ff_00ff_00ff_00ff } else { 0x0000_ffff_0000_ffff });
        self.a.srli(od, src, es);
        self.a.and(od, od, k);
        self.a.and(ev, src, k);
        self.ntemp -= 1;
        if opc == 23 {
            self.a.add(d, ev, od);
        } else {
            let g = self.t();
            self.gtu_l(2 * es, g, ev, od);
            if opc == 20 {
                self.sel(d, g, ev, od);
            } else {
                self.sel(d, g, od, ev);
            }
        }
        self.narrow(es, d, d);
        if !u && opc != 23 {
            let h = self.lanes(es, 1 << (es - 1));
            self.a.xor(d, d, h);
            self.a.zext_w(d, d);
        }
        self.ntemp = m;
    }

    /// ADDP, UMAXP, UMINP, SMAXP, SMINP (vector).
    #[allow(clippy::too_many_arguments)]
    fn pairwise(&mut self, q: bool, u: bool, opc: u32, es: u32, rd: R, rn: R, rm: R) -> bool {
        if es == 64 {
            // ADDP .2d
            if !q {
                return false;
            }
            let m = self.ntemp;
            let (a, b) = (self.vl(rn, 0), self.vl(rn, 1));
            self.a.add(a, a, b);
            self.a.sd(a, STATE, VTMP0);
            let (a, b) = (self.vl(rm, 0), self.vl(rm, 1));
            self.a.add(a, a, b);
            self.vs(rd, 1, a);
            self.a.ld(a, STATE, VTMP0);
            self.vs(rd, 0, a);
            self.ntemp = m;
            return true;
        }
        let m = self.ntemp;
        if q {
            for (k, src) in [rn, rm].into_iter().enumerate() {
                let mm = self.ntemp;
                let r = self.t();
                let t = self.t();
                let x = self.vl(src, 0);
                self.pair_half(u, opc, es, r, x);
                self.a.ld(x, STATE, Self::vreg_off(src) + 8);
                self.pair_half(u, opc, es, t, x);
                self.a.slli(t, t, 32);
                self.a.or(r, r, t);
                self.a.sd(r, STATE, VTMP0 + 8 * k as i32);
                self.ntemp = mm;
            }
            let t = self.t();
            self.a.ld(t, STATE, VTMP0);
            self.vs(rd, 0, t);
            self.a.ld(t, STATE, VTMP0 + 8);
            self.vs(rd, 1, t);
        } else {
            let r = self.t();
            let t = self.t();
            let x = self.vl(rn, 0);
            self.pair_half(u, opc, es, r, x);
            self.a.ld(x, STATE, Self::vreg_off(rm));
            self.pair_half(u, opc, es, t, x);
            self.a.slli(t, t, 32);
            self.a.or(r, r, t);
            self.vset(rd, r, ZERO);
        }
        self.ntemp = m;
        true
    }

    fn two_misc(&mut self, q: bool, u: bool, size: u32, opc: u32, rd: R, rn: R) -> bool {
        let es = 8u32 << size;
        if size == 3 && !q {
            return false;
        }
        match (u, opc) {
            (_, 5) if size == 0 => {}       // CNT, NOT
            (false, 0) if size < 3 => {}    // REV64
            (true, 0) if size < 2 => {}     // REV32
            (false, 1) if size == 0 => {}   // REV16
            (_, 8) | (_, 9) | (false, 10) | (_, 11) => {} // CMGT/CMGE/CMEQ/CMLE/CMLT #0, ABS/NEG
            (false, 18) if size < 3 => {
                // XTN, XTN2
                let m = self.ntemp;
                let r = self.t();
                let t = self.t();
                let x = self.vl(rn, 0);
                self.narrow(es, r, x);
                self.a.ld(x, STATE, Self::vreg_off(rn) + 8);
                self.narrow(es, t, x);
                self.a.slli(t, t, 32);
                self.a.or(r, r, t);
                if q {
                    self.vs(rd, 1, r);
                } else {
                    self.vset(rd, r, ZERO);
                }
                self.ntemp = m;
                return true;
            }
            _ => return false,
        }
        for h in 0..if q { 2 } else { 1 } {
            let m = self.ntemp;
            let x = self.vl(rn, h);
            let d = self.t();
            match (u, opc) {
                (true, 5) => self.a.not(d, x),
                (false, 5) => {
                    // CNT: popcount per byte
                    let (y, k) = (self.t(), self.t());
                    self.a.ld(k, STATE, OFF_CONSTS + 8 * K_55 as i32);
                    self.a.srli(y, x, 1);
                    self.a.and(y, y, k);
                    self.a.sub(d, x, y);
                    self.a.ld(k, STATE, OFF_CONSTS + 8 * K_33 as i32);
                    self.a.srli(y, d, 2);
                    self.a.and(y, y, k);
                    self.a.and(d, d, k);
                    self.a.add(d, d, y);
                    self.a.srli(y, d, 4);
                    self.a.add(d, d, y);
                    self.a.ld(k, STATE, OFF_CONSTS + 8 * K_0F as i32);
                    self.a.and(d, d, k);
                }
                (false, 0) => match es {
                    // REV64
                    8 => self.a.rev8(d, x),
                    16 => {
                        self.a.rev8(d, x);
                        self.swap_in_lanes(d, d, 8);
                    }
                    _ => self.a.rori(d, x, 32),
                },
                (true, 0) => {
                    // REV32
                    if es == 8 {
                        self.a.rev8(d, x);
                        self.a.rori(d, d, 32);
                    } else {
                        self.swap_in_lanes(d, x, 16);
                    }
                }
                (false, 1) => self.swap_in_lanes(d, x, 8), // REV16
                (false, 9) | (true, 9) | (false, 8) | (true, 8) | (false, 10) => {
                    // CMEQ #0 (U0 9), CMLE #0 (U1 9), CMGT #0 (U0 8), CMGE #0 (U1 8), CMLT #0 (U0 10)
                    let s = self.t();
                    if es == 64 {
                        self.a.srai(s, x, 63);
                    } else {
                        let h = self.hmask(es);
                        self.a.and(s, x, h);
                        self.expand(es, s);
                    }
                    match (u, opc) {
                        (false, 10) => self.a.mv(d, s),
                        (true, 8) => self.a.not(d, s),
                        _ => {
                            self.nz_l(es, d, x);
                            match (u, opc) {
                                (false, 9) => self.a.not(d, d),
                                (false, 8) => self.a.andn(d, d, s),
                                _ => {
                                    // x <= 0: zero or negative
                                    self.a.not(d, d);
                                    self.a.or(d, d, s);
                                }
                            }
                        }
                    }
                }
                (true, 11) => self.sub_l(es, d, ZERO, x), // NEG
                (false, 11) => {
                    // ABS
                    let (s, ng) = (self.t(), self.t());
                    if es == 64 {
                        self.a.srai(s, x, 63);
                    } else {
                        let h = self.hmask(es);
                        self.a.and(s, x, h);
                        self.expand(es, s);
                    }
                    self.sub_l(es, ng, ZERO, x);
                    self.sel(d, s, ng, x);
                }
                _ => unreachable!(),
            }
            self.vs(rd, h, d);
            self.ntemp = m;
        }
        self.vupper(rd, q);
        true
    }

    /// Swap the two `half`-bit halves of every 2*half-bit lane.
    fn swap_in_lanes(&mut self, d: Reg, x: Reg, half: u32) {
        let m = self.ntemp;
        let k = self.kc(if half == 8 { 0x00ff_00ff_00ff_00ff } else { 0x0000_ffff_0000_ffff });
        let y = self.t();
        self.a.srli(y, x, half);
        self.a.and(y, y, k);
        self.a.and(d, x, k);
        self.a.slli(d, d, half);
        self.a.or(d, d, y);
        self.ntemp = m;
    }

    /// ADDV, UMAXV, UMINV, SMAXV, SMINV.
    fn across(&mut self, q: bool, u: bool, size: u32, opc: u32, rd: R, rn: R) -> bool {
        let es = 8u32 << size;
        if size == 3 || (size == 2 && !q) {
            return false;
        }
        let kind = match (u, opc) {
            (false, 27) => 0, // ADDV
            (true, 10) => 1,  // UMAXV
            (true, 26) => 2,  // UMINV
            (false, 10) => 3, // SMAXV
            (false, 26) => 4, // SMINV
            _ => return false,
        };
        let m = self.ntemp;
        let x = self.vl(rn, 0);
        let op = |tr: &mut Tr, d: Reg, a: Reg, b: Reg| {
            let mm = tr.ntemp;
            match kind {
                0 => tr.add_l(es, d, a, b),
                _ => {
                    let g = tr.t();
                    if kind <= 2 {
                        tr.gtu_l(es, g, a, b);
                    } else {
                        tr.gts_l(es, g, a, b);
                    }
                    if kind == 1 || kind == 3 {
                        tr.sel(d, g, a, b);
                    } else {
                        tr.sel(d, g, b, a);
                    }
                }
            }
            tr.ntemp = mm;
        };
        if q {
            let mm = self.ntemp;
            let y = self.vl(rn, 1);
            let d = self.t();
            op(self, d, x, y);
            self.a.mv(x, d);
            self.ntemp = mm;
        }
        // fold the 64 bits: lanes k apart
        let mut k = 32;
        while k >= es {
            let mm = self.ntemp;
            let y = self.t();
            let d = self.t();
            self.a.rori(y, x, k);
            op(self, d, x, y);
            self.a.mv(x, d);
            self.ntemp = mm;
            k /= 2;
        }
        match es {
            8 => self.a.andi(x, x, 0xff),
            16 => self.a.zext_h(x, x),
            _ => self.a.zext_w(x, x),
        }
        self.vset(rd, x, ZERO);
        self.ntemp = m;
        true
    }

    /// UZP1/2, TRN1/2, ZIP1/2.
    fn permute(&mut self, q: bool, size: u32, opc: u32, rd: R, rn: R, rm: R) -> bool {
        let es = 8u32 << size;
        if size == 3 && !q {
            return false;
        }
        let m = self.ntemp;
        match opc {
            1 | 5 => {
                // UZP1 (even elements), UZP2 (odd)
                let odd = opc == 5;
                if es == 64 {
                    let a = self.vl(rn, odd as i32);
                    let b = self.vl(rm, odd as i32);
                    self.vs(rd, 0, a);
                    self.vs(rd, 1, b);
                } else {
                    // one 64-bit result word from two source words
                    let srcs: Vec<(R, i32)> = if q { vec![(rn, 0), (rn, 1), (rm, 0), (rm, 1)] } else { vec![(rn, 0), (rm, 0)] };
                    for (k, pair) in srcs.chunks(2).enumerate() {
                        let mm = self.ntemp;
                        let (r, t) = (self.t(), self.t());
                        let x = self.vl(pair[0].0, pair[0].1);
                        if odd {
                            self.a.srli(x, x, es);
                        }
                        self.narrow(es, r, x);
                        self.a.ld(x, STATE, Self::vreg_off(pair[1].0) + 8 * pair[1].1);
                        if odd {
                            self.a.srli(x, x, es);
                        }
                        self.narrow(es, t, x);
                        self.a.slli(t, t, 32);
                        self.a.or(r, r, t);
                        self.a.sd(r, STATE, VTMP0 + 8 * k as i32);
                        self.ntemp = mm;
                    }
                    let t = self.t();
                    self.a.ld(t, STATE, VTMP0);
                    if q {
                        self.vs(rd, 0, t);
                        self.a.ld(t, STATE, VTMP0 + 8);
                        self.vs(rd, 1, t);
                    } else {
                        self.vset(rd, t, ZERO);
                    }
                }
            }
            3 | 7 => {
                // ZIP1 (low halves), ZIP2 (high halves)
                let hi = opc == 7;
                if es == 64 {
                    let a = self.vl(rn, hi as i32);
                    let b = self.vl(rm, hi as i32);
                    self.vs(rd, 0, a);
                    self.vs(rd, 1, b);
                } else {
                    // source: the low or high 64 bits (Q) or 32 bits (!Q) of each operand
                    let (a, b) = if q {
                        (self.vl(rn, hi as i32), self.vl(rm, hi as i32))
                    } else {
                        let (a, b) = (self.vl(rn, 0), self.vl(rm, 0));
                        if hi {
                            self.a.srli(a, a, 32);
                            self.a.srli(b, b, 32);
                        }
                        (a, b)
                    };
                    let (r, t) = (self.t(), self.t());
                    self.spread(es, r, a);
                    self.spread(es, t, b);
                    self.a.slli(t, t, es);
                    self.a.or(r, r, t);
                    if q {
                        let r2 = self.t();
                        self.a.srli(a, a, 32);
                        self.a.srli(b, b, 32);
                        self.spread(es, r2, a);
                        self.spread(es, t, b);
                        self.a.slli(t, t, es);
                        self.a.or(r2, r2, t);
                        self.vs(rd, 1, r2);
                        self.vs(rd, 0, r);
                    } else {
                        self.vset(rd, r, ZERO);
                    }
                }
            }
            2 | 6 => {
                // TRN1, TRN2
                let second = opc == 6;
                for h in 0..if q { 2 } else { 1 } {
                    let mm = self.ntemp;
                    let a = self.vl(rn, h);
                    let b = self.vl(rm, h);
                    let d = self.t();
                    if es == 64 {
                        // TRN1: [n.lo, m.lo], TRN2: [n.hi, m.hi]
                        let src = if h == 0 { rn } else { rm };
                        self.a.ld(d, STATE, Self::vreg_off(src) + 8 * second as i32);
                        self.a.sd(d, STATE, VTMP0 + 8 * h);
                        self.ntemp = mm;
                        continue;
                    }
                    let k = self.lanes(2 * es, low_mask(es));
                    if second {
                        self.a.srli(a, a, es);
                        self.a.and(a, a, k);
                        self.a.slli(k, k, es);
                        self.a.and(b, b, k);
                    } else {
                        self.a.and(a, a, k);
                        self.a.and(b, b, k);
                        self.a.slli(b, b, es);
                    }
                    self.a.or(d, a, b);
                    self.vs(rd, h, d);
                    self.ntemp = mm;
                }
                if es == 64 {
                    let t = self.t();
                    self.a.ld(t, STATE, VTMP0);
                    self.vs(rd, 0, t);
                    self.a.ld(t, STATE, VTMP0 + 8);
                    self.vs(rd, 1, t);
                }
                self.vupper(rd, q);
            }
            _ => {
                self.ntemp = m;
                return false;
            }
        }
        self.ntemp = m;
        true
    }

    fn ext(&mut self, q: bool, imm4: u32, rd: R, rn: R, rm: R) -> bool {
        if !q && imm4 >= 8 {
            return false;
        }
        let m = self.ntemp;
        // the source as 64-bit words: [Vn.lo, Vn.hi, Vm.lo, Vm.hi] (Q) or [Vn.lo, Vm.lo]
        let words: Vec<(R, i32)> = if q { vec![(rn, 0), (rn, 1), (rm, 0), (rm, 1)] } else { vec![(rn, 0), (rm, 0)] };
        let (k, r) = ((imm4 / 8) as usize, imm4 % 8);
        let n_out = if q { 2 } else { 1 };
        for j in 0..n_out {
            let mm = self.ntemp;
            let lo = self.vl(words[k + j].0, words[k + j].1);
            if r != 0 {
                let hi = self.vl(words[k + j + 1].0, words[k + j + 1].1);
                self.a.srli(lo, lo, 8 * r);
                self.a.slli(hi, hi, 64 - 8 * r);
                self.a.or(lo, lo, hi);
            }
            self.a.sd(lo, STATE, VTMP0 + 8 * j as i32);
            self.ntemp = mm;
        }
        let t = self.t();
        self.a.ld(t, STATE, VTMP0);
        if q {
            self.vs(rd, 0, t);
            self.a.ld(t, STATE, VTMP0 + 8);
            self.vs(rd, 1, t);
        } else {
            self.vset(rd, t, ZERO);
        }
        self.ntemp = m;
        true
    }

    /// TBL/TBX with 1-4 table registers (consecutive in CpuState unless they wrap).
    fn tbl(&mut self, q: bool, len: u32, tbx: bool, rd: R, rn: R, rm: R) -> bool {
        if rn as u32 + len > 32 {
            return false;
        }
        let m = self.ntemp;
        let limit = 16 * len as i32;
        let tab = Self::vreg_off(rn);
        for h in 0..if q { 2 } else { 1 } {
            let mm = self.ntemp;
            let (acc, oob, i, ok, v) = (self.t(), self.t(), self.t(), self.t(), self.t());
            self.a.li(acc, 0);
            if tbx {
                self.a.li(oob, 0);
            }
            for b in 0..8 {
                self.a.lbu(i, STATE, Self::vreg_off(rm) + 8 * h + b);
                self.a.sltiu(ok, i, limit);
                self.a.neg(ok, ok);
                // (the index, cut to a power of two >= the table: stays inside CpuState;
                // out-of-range bytes are masked off)
                self.a.andi(i, i, if len == 3 { 63 } else { limit - 1 });
                self.a.add(i, i, STATE);
                self.a.lbu(v, i, tab);
                self.a.and(v, v, ok);
                if b > 0 {
                    self.a.slli(v, v, 8 * b as u32);
                }
                self.a.or(acc, acc, v);
                if tbx {
                    self.a.not(ok, ok);
                    self.a.andi(ok, ok, 0xff);
                    if b > 0 {
                        self.a.slli(ok, ok, 8 * b as u32);
                    }
                    self.a.or(oob, oob, ok);
                }
            }
            if tbx {
                let d = self.vl(rd, h);
                self.a.and(d, d, oob);
                self.a.or(acc, acc, d);
            }
            self.a.sd(acc, STATE, VTMP0 + 8 * h);
            self.ntemp = mm;
        }
        let t = self.t();
        self.a.ld(t, STATE, VTMP0);
        if q {
            self.vs(rd, 0, t);
            self.a.ld(t, STATE, VTMP0 + 8);
            self.vs(rd, 1, t);
        } else {
            self.vset(rd, t, ZERO);
        }
        self.ntemp = m;
        true
    }

    /// x >> sh in each es-bit lane (logical; sh <= es), into d.
    fn ushr_l(&mut self, es: u32, d: Reg, x: Reg, sh: u32) {
        if sh >= es {
            self.a.li(d, 0);
            return;
        }
        self.a.srli(d, x, sh);
        if es < 64 {
            let m = self.ntemp;
            let k = self.lanes(es, low_mask(es - sh));
            self.a.and(d, d, k);
            self.ntemp = m;
        }
    }

    /// x >> sh in each es-bit lane (arithmetic; 1 <= sh <= es), into d.
    fn sshr_l(&mut self, es: u32, d: Reg, x: Reg, sh: u32) {
        if es == 64 {
            self.a.srai(d, x, sh.min(63));
            return;
        }
        let m = self.ntemp;
        self.ushr_l(es, d, x, sh);
        let h = self.hmask(es);
        let s = self.t();
        self.a.and(s, x, h);
        // the sign bit, copied into the sh bits below and at it
        self.a.srli(h, s, sh - 1);
        self.a.sub(h, s, h);
        self.a.or(s, s, h);
        self.a.or(d, d, s);
        self.ntemp = m;
    }

    fn shl_l(&mut self, es: u32, d: Reg, x: Reg, sh: u32) {
        self.a.slli(d, x, sh);
        if es < 64 && sh > 0 {
            let m = self.ntemp;
            let k = self.lanes(es, low_mask(es) & !low_mask(sh));
            self.a.and(d, d, k);
            self.ntemp = m;
        }
    }

    fn shift_imm(&mut self, q: bool, u: bool, immhb: u32, opc: u32, rd: R, rn: R) -> bool {
        let immh = immhb >> 3;
        let hsb = 31 - immh.leading_zeros(); // 0..3
        let es = 8u32 << hsb;
        let rsh = 2 * es - immhb; // right shift amount
        let lsh = immhb - es; // left shift amount
        match (u, opc) {
            (_, 0) | (_, 2) | (false, 10) | (true, 10) | (true, 8) => {
                if es == 64 && !q {
                    return false;
                }
                for h in 0..if q { 2 } else { 1 } {
                    let m = self.ntemp;
                    let x = self.vl(rn, h);
                    let d = self.t();
                    match (u, opc) {
                        (true, 0) => self.ushr_l(es, d, x, rsh),
                        (false, 0) => self.sshr_l(es, d, x, rsh),
                        (_, 2) => {
                            // USRA, SSRA
                            let s = self.t();
                            if u {
                                self.ushr_l(es, s, x, rsh);
                            } else {
                                self.sshr_l(es, s, x, rsh);
                            }
                            let o = self.vl(rd, h);
                            self.add_l(es, d, o, s);
                        }
                        (false, 10) => self.shl_l(es, d, x, lsh),
                        (true, 10) => {
                            // SLI: keep the destination's low lsh bits of each lane
                            let s = self.t();
                            self.shl_l(es, s, x, lsh);
                            let o = self.vl(rd, h);
                            let k = self.lanes(es, low_mask(lsh));
                            self.a.and(o, o, k);
                            self.a.or(d, o, s);
                        }
                        (true, 8) => {
                            // SRI: keep the destination's top rsh bits of each lane
                            let s = self.t();
                            self.ushr_l(es, s, x, rsh);
                            let o = self.vl(rd, h);
                            let k = self.lanes(es, low_mask(es) & !low_mask(es - rsh));
                            self.a.and(o, o, k);
                            self.a.or(d, o, s);
                        }
                        _ => unreachable!(),
                    }
                    self.vs(rd, h, d);
                    self.ntemp = m;
                }
                self.vupper(rd, q);
                true
            }
            (false, 16) if es < 64 => {
                // SHRN, SHRN2: source lanes 2*es, shift right by 1..es, keep es bits
                let m = self.ntemp;
                let (r, t) = (self.t(), self.t());
                let x = self.vl(rn, 0);
                self.a.srli(x, x, rsh);
                self.narrow(es, r, x);
                self.a.ld(x, STATE, Self::vreg_off(rn) + 8);
                self.a.srli(x, x, rsh);
                self.narrow(es, t, x);
                self.a.slli(t, t, 32);
                self.a.or(r, r, t);
                if q {
                    self.vs(rd, 1, r);
                } else {
                    self.vset(rd, r, ZERO);
                }
                self.ntemp = m;
                true
            }
            (_, 20) if es < 64 => {
                // USHLL/SSHLL (UXTL/SXTL): widen the low (or, Q, high) half's lanes, shift
                let m = self.ntemp;
                let src = self.vl(rn, q as i32);
                for h in 0..2 {
                    let mm = self.ntemp;
                    let d = self.t();
                    if h == 1 {
                        self.a.srli(src, src, 32);
                    }
                    self.spread(es, d, src);
                    if !u {
                        if es == 32 {
                            self.a.sext_w(d, d);
                        } else {
                            // sign-extend each es-bit value in its 2*es-bit lane
                            let k = self.lanes(2 * es, 1 << (es - 1));
                            let e = self.t();
                            self.a.xor(e, d, k);
                            self.sub_l(2 * es, d, e, k);
                        }
                    }
                    if lsh > 0 {
                        self.shl_l(2 * es, d, d, lsh);
                    }
                    self.a.sd(d, STATE, VTMP0 + 8 * h);
                    self.ntemp = mm;
                }
                let t = self.t();
                self.a.ld(t, STATE, VTMP0);
                self.vs(rd, 0, t);
                self.a.ld(t, STATE, VTMP0 + 8);
                self.vs(rd, 1, t);
                self.ntemp = m;
                true
            }
            _ => false,
        }
    }

    /// LD1/ST1 (multiple structures, 1-4 registers), with post-index.
    fn ldst_multiple(&mut self, w: u32, q: bool, rt: R, rn: R, rm: R) -> bool {
        let load = (w >> 22) & 1 == 1;
        let post = (w >> 23) & 1 == 1;
        let nregs = match bits(w, 15, 12) {
            0b0111 => 1,
            0b1010 => 2,
            0b0110 => 3,
            0b0010 => 4,
            _ => return false,
        };
        let base_r = if rn == 31 { SP } else { rn };
        let m = self.ntemp;
        let base = self.rd(base_r, Rd::X);
        let t = self.t();
        let step = if q { 16 } else { 8 };
        for j in 0..nregs {
            let v = ((rt as u32 + j) % 32) as R;
            let off = (j * step) as i32;
            let vo = Self::vreg_off(v);
            if load {
                self.a.ld(t, base, off);
                self.a.sd(t, STATE, vo);
                if q {
                    self.a.ld(t, base, off + 8);
                    self.a.sd(t, STATE, vo + 8);
                } else {
                    self.a.sd(ZERO, STATE, vo + 8);
                }
            } else {
                self.a.ld(t, STATE, vo);
                self.a.sd(t, base, off);
                if q {
                    self.a.ld(t, STATE, vo + 8);
                    self.a.sd(t, base, off + 8);
                }
            }
        }
        if post {
            let nb = self.t();
            if rm == 31 {
                self.a.addi(nb, base, (nregs * step) as i32);
            } else {
                let x = self.rd(rm, Rd::X);
                self.a.add(nb, base, x);
            }
            self.wr(base_r, nb);
        }
        self.ntemp = m;
        true
    }

    /// LD1/ST1 (single structure, one lane) and LD1R, with post-index.
    fn ldst_single(&mut self, w: u32, q: bool, size: u32, rt: R, rn: R, rm: R) -> bool {
        let load = (w >> 22) & 1 == 1;
        let post = (w >> 23) & 1 == 1;
        if (w >> 21) & 1 == 1 {
            return false; // LD2/LD4 and friends
        }
        let opcode = bits(w, 15, 13);
        let s = (w >> 12) & 1;
        let qb = q as u32;
        let (esz, index, replicate) = match opcode {
            0b000 => (0, (qb << 3) | (s << 2) | size, false),
            0b010 if size & 1 == 0 => (1, (qb << 2) | (s << 1) | (size >> 1), false),
            0b100 if size == 0 => (2, (qb << 1) | s, false),
            0b100 if size == 1 && s == 0 => (3, qb, false),
            0b110 if load && s == 0 => (size, 0, true),
            _ => return false,
        };
        let base_r = if rn == 31 { SP } else { rn };
        let m = self.ntemp;
        let base = self.rd(base_r, Rd::X);
        let t = self.t();
        let vo = Self::vreg_off(rt) + ((index as i32) << esz);
        if replicate {
            self.a.load(esz, false, t, base, 0);
            let r = self.replicate(t, esz as u8);
            self.vset(rt, r, if q { r } else { ZERO });
        } else if load {
            self.a.load(esz, false, t, base, 0);
            self.a.store(esz, t, STATE, vo);
        } else {
            self.a.load(esz, false, t, STATE, vo);
            self.a.store(esz, t, base, 0);
        }
        if post {
            let nb = self.t();
            if rm == 31 {
                self.a.addi(nb, base, 1 << esz);
            } else {
                let x = self.rd(rm, Rd::X);
                self.a.add(nb, base, x);
            }
            self.wr(base_r, nb);
        }
        self.ntemp = m;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::rep;
    #[test]
    fn reps() {
        assert_eq!(rep(8, 0x1f), 0x1f1f_1f1f_1f1f_1f1f);
        assert_eq!(rep(16, 0xff00), 0xff00_ff00_ff00_ff00);
        assert_eq!(rep(32, 1), 0x0000_0001_0000_0001);
        assert_eq!(rep(64, 5), 5);
    }
}
