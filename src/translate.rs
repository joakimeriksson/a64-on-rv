//! A64 -> RV64 block translator.
//!
//! A block is a run of guest instructions ending at an unconditional or indirect branch, SVC,
//! BRK, an undefined instruction or a length limit; a conditional branch leaves through an
//! exit stub when taken and the block continues. It is translated into one host function
//! with the C calling convention:
//!
//! ```text
//!   a0 = &mut CpuState, a1 = guest PC of the block's first instruction
//!   returns an exit reason (state::exit) in a0, with state.pc = next guest PC
//! ```
//!
//! Guest registers live in `CpuState`; each instruction loads its operands into caller-saved
//! temporaries (t0-t6, a2-a7) and stores its results back. NZCV are kept as four 0/1 words and
//! are computed only by flag-setting instructions whose flags may be read later (a backward
//! liveness pass over the block; flags are assumed live at block exit).
//!
//! The emitted code is position independent and contains no absolute addresses: guest
//! addresses (branch targets, ADR/ADRP results, literal addresses, link values) are formed
//! from a1 plus a constant. The constant depends only on the instruction bytes, their offset
//! from the block start and the block's offset within its 4 KiB page (for ADRP). A block's
//! translation is therefore a pure function of the module bytes and the module-relative
//! address, as long as modules are loaded page aligned; that is what an ahead-of-time cache
//! needs.

use crate::a64::decode::*;
use crate::rv::asm::{fits_i12, writes_mask, Asm, Reg, RA, SP as SP_REG, F0, F1, F2, F3, A0, A1, A2, A3, A4, A5, A6, A7, S0, S1, S10, S11, S2, S3, S4, S5, S6, S7, S8, S9, T0, T1, T2, T3, T4, T5, T6, ZERO};
use crate::state::*;

/// Where each guest instruction's code starts: (host word index, guest instruction index).
pub type InsnMap = Vec<(u32, u32)>;

/// An exit stub of a block: the index of its link word in the block's code, and the
/// branch target as an offset from the block's first instruction.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    pub word: u32,
    pub delta: i32,
}

pub struct Block {
    pub code: Vec<u32>,
    /// Number of guest instructions covered (the block spans `4 * n_insns` bytes).
    pub n_insns: u32,
    pub map: InsnMap,
}

pub const MAX_BLOCK_INSNS: usize = 128;

const STATE: Reg = A0;
const BPC: Reg = A1;
const TEMPS: [Reg; 9] = [T0, T1, T2, T3, T4, T5, T6, A2, A3];

/// Guest registers kept in host registers in all translated code (the same mapping in every
/// block, so chained blocks pass them along): (guest register, host register). The others
/// live in `CpuState`. The entry trampoline loads them, its exit path stores them back, so
/// `CpuState` is complete whenever the runtime looks at it.
pub const MAPPED: [(R, Reg); 12] =
    [(SP, S0), (0, S1), (1, S2), (2, S3), (3, S4), (4, S5), (9, S6), (19, S7), (20, S8), (26, S9), (29, S10), (30, S11)];

/// NZCV, as 0/1 values in host registers (caller-saved: kept in `CpuState` around helper calls).
pub const FLAG_N: Reg = A4;
pub const FLAG_Z: Reg = A5;
pub const FLAG_C: Reg = A6;
pub const FLAG_V: Reg = A7;
const FLAGS: [(Reg, i32); 4] = [(FLAG_N, OFF_N), (FLAG_Z, OFF_Z), (FLAG_C, OFF_C), (FLAG_V, OFF_V)];

const fn host_map() -> [Reg; 33] {
    let mut m = [0; 33];
    let mut k = 0;
    while k < MAPPED.len() {
        m[MAPPED[k].0 as usize] = MAPPED[k].1;
        k += 1;
    }
    m
}
const HOST_OF: [Reg; 33] = host_map();

/// The host register holding guest register `r` (X0-X30, SP = 32), if it is mapped.
#[inline]
pub fn host_reg(r: R) -> Option<Reg> {
    match HOST_OF.get(r as usize) {
        Some(&h) if h != 0 => Some(h),
        _ => None,
    }
}

/// Offsets (in instructions) of the entry points of the trampoline `emit_trampoline` writes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Trampoline {
    /// `enter(state, pc, code) -> exit reason`: run translated code (C calling convention).
    pub enter: u32,
    /// Signal handler targets (a0 = exit reason, a1 = the host SP `enter` saved in
    /// `CpuState::host_sp`): leave translated code as if the block had returned a0, storing
    /// the mapped guest registers and flags from the host registers (a fault in translated
    /// code: they hold the guest's values) or not (a fault in a helper: `CpuState` is
    /// already up to date, the registers are the helper's).
    pub abandon_save: u32,
    pub abandon_nosave: u32,
}

/// Emit the entry trampoline: saves the host's callee-saved registers and the state pointer,
/// records the host SP in `CpuState::host_sp`, loads the mapped guest registers and flags,
/// calls the block; on return stores them back and restores the host registers.
pub fn emit_trampoline(a: &mut Asm) -> Trampoline {
    // (translated code uses only the temporary FP registers ft0-ft3, and the helpers it
    // calls preserve fs0-fs11: no need to save those)
    const FRAME: i32 = 112;
    let enter = a.pos() as u32;
    a.addi(SP_REG, SP_REG, -FRAME);
    a.sd(RA, SP_REG, 0);
    for (k, r) in [S0, S1, S2, S3, S4, S5, S6, S7, S8, S9, S10, S11].iter().enumerate() {
        a.sd(*r, SP_REG, 8 + 8 * k as i32);
    }
    a.sd(A0, SP_REG, 104);
    a.sd(SP_REG, A0, OFF_HOST_SP);
    for &(g, h) in &MAPPED {
        a.ld(h, A0, xoff(g));
    }
    for &(h, off) in &FLAGS {
        a.ld(h, A0, off);
    }
    a.jalr(RA, A2, 0);
    let save = a.label();
    let nosave = a.label();
    a.bind(save);
    a.ld(T0, SP_REG, 104);
    for &(g, h) in &MAPPED {
        a.sd(h, T0, xoff(g));
    }
    for &(h, off) in &FLAGS {
        a.sd(h, T0, off);
    }
    a.bind(nosave);
    a.ld(RA, SP_REG, 0);
    for (k, r) in [S0, S1, S2, S3, S4, S5, S6, S7, S8, S9, S10, S11].iter().enumerate() {
        a.ld(*r, SP_REG, 8 + 8 * k as i32);
    }
    a.addi(SP_REG, SP_REG, FRAME);
    a.ret();
    let abandon_save = a.pos() as u32;
    a.mv(SP_REG, A1);
    a.j(save);
    let abandon_nosave = a.pos() as u32;
    a.mv(SP_REG, A1);
    a.j(nosave);
    a.finish();
    Trampoline { enter, abandon_save, abandon_nosave }
}

/// How to read a guest register.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rd {
    /// 64-bit value
    X,
    /// low 32 bits, zero-extended
    Wz,
    /// low 32 bits, sign-extended
    Ws,
}

fn xoff(r: R) -> i32 {
    debug_assert!(r != ZR);
    if r == SP {
        OFF_SP
    } else {
        OFF_X + r as i32 * 8
    }
}

/// How a cached host register holds a guest register's value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Full,
    /// the low 32 bits, zero-extended
    Z32,
    /// the low 32 bits, sign-extended
    S32,
}

/// A guest register that is also in a temporary (see `Tr::begin_unit`).
#[derive(Clone, Copy)]
struct Cached {
    g: R,
    h: Reg,
    held: Held,
    /// (pending entries) the word that made `h` hold the value: a load of it into `h`
    /// (`load`) or the store of `h` to it; and `Asm::binds` then
    pos: u32,
    load: bool,
    binds: u32,
    /// the last unit that used it
    used: u32,
}
const NO_CACHED: Cached = Cached { g: 0, h: 0, held: Held::Full, pos: 0, load: false, binds: 0, used: 0 };
const NCACHE: usize = 16;
const NPEND: usize = 8;

pub(crate) struct Tr {
    pub(crate) a: Asm,
    /// Offset of the current instruction from the block start, in bytes.
    pub(crate) off: i64,
    /// Block start PC modulo 4096 (all the translation may depend on).
    pub(crate) page_off: i64,
    pub(crate) ntemp: usize,
    pub(crate) need_flags: bool,
    /// The flags (F_N | F_Z | F_C | F_V) read after this instruction.
    pub(crate) need: u8,
    /// Exit stubs: (word index of the link word, target's offset from the block start).
    pub(crate) sites: Vec<Site>,
    // Guest registers that live in CpuState are also kept in temporaries between the
    // instructions of a block (write-through: every write still goes to CpuState, so it is
    // complete whenever a fault, signal or helper looks at it; the cache only saves loads).
    // An entry made by an instruction is checked against the code it emitted when the
    // instruction is done (`end_unit`).
    /// the order `t` hands out temporaries in during this unit
    order: [Reg; TEMPS.len()],
    /// host registers (bit mask) holding cached values this unit has read
    pinned: u32,
    /// host registers holding cached values (a superset during a unit)
    held: u32,
    /// the `held` that `order` was made for
    order_held: u32,
    /// an entry was dropped since `held` was last recomputed
    removed: bool,
    unit_start: usize,
    unit: u32,
    cache: [Cached; NCACHE],
    ncache: usize,
    pend: [Cached; NPEND],
    npend: usize,
}

impl Tr {
    pub(crate) fn new(a: Asm, page_off: i64, sites: Vec<Site>) -> Tr {
        Tr {
            a,
            off: 0,
            page_off,
            ntemp: 0,
            need_flags: false,
            need: 0,
            sites,
            order: TEMPS,
            pinned: 0,
            held: 0,
            order_held: 0,
            removed: false,
            unit_start: 0,
            unit: 0,
            cache: [NO_CACHED; NCACHE],
            ncache: 0,
            pend: [NO_CACHED; NPEND],
            npend: 0,
        }
    }

    pub(crate) fn t(&mut self) -> Reg {
        loop {
            let r = self.order[self.ntemp];
            self.ntemp += 1;
            // (a cached value this instruction has read is still needed)
            if self.pinned & (1 << r) == 0 {
                if self.held & (1 << r) != 0 {
                    self.evict_host(r);
                    self.held &= !(1 << r);
                }
                return r;
            }
        }
    }

    /// Start translating one instruction (or a fused group). Temporaries are handed out
    /// free ones first, then the ones holding cached registers, least recently used first.
    pub(crate) fn begin_unit(&mut self) {
        self.a.barrier();
        self.unit_start = self.a.code.len();
        self.a.written = 0;
        self.unit += 1;
        self.pinned = 0;
        self.npend = 0;
        self.ntemp = 0;
        let held = self.held;
        if held == self.order_held {
            return;
        }
        self.order_held = held;
        let mut n = 0;
        for &r in &TEMPS {
            if held & (1 << r) == 0 {
                self.order[n] = r;
                n += 1;
            }
        }
        for &r in &TEMPS {
            if held & (1 << r) != 0 {
                self.order[n] = r;
                n += 1;
            }
        }
    }

    /// The registers this unit's code has written so far (all of them after a call).
    fn unit_writes(&self) -> u32 {
        self.a.written
    }

    /// Finish a unit: drop the cached registers its code overwrote, keep the entries it
    /// made that still hold.
    pub(crate) fn end_unit(&mut self) {
        let wmask = self.unit_writes();
        if wmask != 0 && self.ncache != 0 {
            let mut k = 0;
            while k < self.ncache {
                if wmask & (1 << self.cache[k].h) != 0 {
                    self.ncache -= 1;
                    self.cache[k] = self.cache[self.ncache];
                    self.removed = true;
                } else {
                    k += 1;
                }
            }
        }
        for i in 0..self.npend {
            let mut p = self.pend[i];
            let pos = p.pos as usize;
            // a label bound since: a path that skipped this may join the code after it
            if p.binds != self.a.binds {
                continue;
            }
            if p.load && writes_mask(self.a.code[pos]) != 1 << p.h {
                continue;
            }
            if self.a.code[pos + 1..].iter().any(|&w| writes_mask(w) & (1 << p.h) != 0) {
                continue;
            }
            p.used = self.unit;
            self.held |= 1 << p.h;
            if self.ncache == NCACHE {
                let mut k = 0;
                for j in 1..NCACHE {
                    if self.cache[j].used < self.cache[k].used {
                        k = j;
                    }
                }
                self.cache[k] = p;
                self.removed = true;
            } else {
                self.cache[self.ncache] = p;
                self.ncache += 1;
            }
        }
        self.npend = 0;
        if self.removed {
            self.removed = false;
            self.recount();
        }
    }

    /// Recompute `held` from the entries.
    fn recount(&mut self) {
        let mut held = 0u32;
        for c in &self.cache[..self.ncache] {
            held |= 1 << c.h;
        }
        self.held = held;
    }

    /// Drop every cached copy of guest register `r` (it is being written).
    fn forget(&mut self, r: R) {
        if self.ncache == 0 && self.npend == 0 {
            return;
        }
        let mut k = 0;
        while k < self.ncache {
            if self.cache[k].g == r {
                self.ncache -= 1;
                self.cache[k] = self.cache[self.ncache];
                self.removed = true;
            } else {
                k += 1;
            }
        }
        let mut k = 0;
        while k < self.npend {
            if self.pend[k].g == r {
                self.npend -= 1;
                self.pend[k] = self.pend[self.npend];
            } else {
                k += 1;
            }
        }
    }

    fn evict_host(&mut self, h: Reg) {
        let mut k = 0;
        while k < self.ncache {
            if self.cache[k].h == h {
                self.ncache -= 1;
                self.cache[k] = self.cache[self.ncache];
                self.removed = true;
            } else {
                k += 1;
            }
        }
    }

    /// A cached copy of guest register `r` (a full one if `full`), pinned for this unit.
    fn lookup(&mut self, r: R, full: bool) -> Option<(Reg, Held)> {
        if self.ncache == 0 {
            return None;
        }
        let mut k = 0;
        while k < self.ncache {
            let c = self.cache[k];
            if c.g == r && (!full || c.held == Held::Full) {
                // (written by this unit's code so far: no longer the value)
                let h = c.h;
                if self.unit_writes() & (1 << h) != 0 {
                    self.ncache -= 1;
                    self.cache[k] = self.cache[self.ncache];
                    self.removed = true;
                    continue;
                }
                self.cache[k].used = self.unit;
                self.pinned |= 1 << h;
                return Some((h, c.held));
            }
            k += 1;
        }
        None
    }

    /// Note that the last word emitted made temporary `h` hold guest register `g`.
    fn pend_add(&mut self, g: R, h: Reg, held: Held, load: bool) {
        if self.npend < NPEND && TEMPS.contains(&h) {
            self.pend[self.npend] = Cached { g, h, held, pos: self.a.code.len() as u32 - 1, load, binds: self.a.binds, used: 0 };
            self.npend += 1;
        }
    }

    /// A register holding guest register `r` read as `how`: for a mapped register read as
    /// X, its host register (which the caller must not write).
    pub(crate) fn rd(&mut self, r: R, how: Rd) -> Reg {
        if r == ZR {
            return ZERO;
        }
        if let Some(h) = host_reg(r) {
            return match how {
                Rd::X => h,
                Rd::Wz => {
                    let t = self.t();
                    self.a.zext_w(t, h);
                    t
                }
                Rd::Ws => {
                    let t = self.t();
                    self.a.sext_w(t, h);
                    t
                }
            };
        }
        if let Some((h, held)) = self.lookup(r, how == Rd::X) {
            return match how {
                Rd::X => h,
                Rd::Wz => {
                    let t = self.t();
                    if held == Held::Z32 {
                        self.a.mv(t, h);
                    } else {
                        self.a.zext_w(t, h);
                    }
                    t
                }
                Rd::Ws => {
                    let t = self.t();
                    if held == Held::S32 {
                        self.a.mv(t, h);
                    } else {
                        self.a.sext_w(t, h);
                    }
                    t
                }
            };
        }
        let t = self.t();
        let held = match how {
            Rd::X => {
                self.a.ld(t, STATE, xoff(r));
                Held::Full
            }
            Rd::Wz => {
                self.a.lwu(t, STATE, xoff(r));
                Held::Z32
            }
            Rd::Ws => {
                self.a.lw(t, STATE, xoff(r));
                Held::S32
            }
        };
        self.pend_add(r, t, held, true);
        t
    }

    fn rdsf(&mut self, r: R, sf: bool) -> Reg {
        self.rd(r, if sf { Rd::X } else { Rd::Wz })
    }

    /// A register whose low 32 bits are guest register `r`'s (the upper bits are
    /// unspecified), for 32-bit operations whose result's low half depends only on their
    /// operands' low halves and is zero-extended afterwards. A mapped register is
    /// returned as it is (the caller must not write it).
    fn rd_lo(&mut self, r: R) -> Reg {
        if r == ZR {
            return ZERO;
        }
        if let Some(h) = host_reg(r) {
            return h;
        }
        if let Some((h, _)) = self.lookup(r, false) {
            return h;
        }
        let t = self.t();
        self.a.lw(t, STATE, xoff(r));
        self.pend_add(r, t, Held::S32, true);
        t
    }

    /// Operand 2 of a 32-bit shifted-register instruction, as `rd_lo` gives it: only the
    /// low 32 bits are meaningful.
    fn shifted_lo(&mut self, rm: R, shift: Shift, amount: u8) -> Reg {
        let x = self.rd_lo(rm);
        if amount == 0 || x == ZERO {
            return x;
        }
        let amt = amount as u32;
        let t = self.t();
        match shift {
            Shift::Lsl => self.a.slliw(t, x, amt),
            Shift::Lsr => self.a.srliw(t, x, amt),
            Shift::Asr => self.a.sraiw(t, x, amt),
            Shift::Ror => self.a.roriw(t, x, amt),
        }
        t
    }

    /// Write a 64-bit value.
    pub(crate) fn wr(&mut self, r: R, v: Reg) {
        if r == ZR {
            return;
        }
        match host_reg(r) {
            Some(h) => {
                // a temporary computed just for this: compute into h directly
                if !(TEMPS.contains(&v) && self.a.retarget_last(v, h)) {
                    self.a.mv(h, v);
                }
            }
            None => {
                self.forget(r);
                self.a.sd(v, STATE, xoff(r));
                self.pend_add(r, v, Held::Full, false);
            }
        }
    }

    /// Write a result of width sf; for 32 bits, `v` is zero-extended first (clobbers v unless
    /// `v` is already known to be zero-extended).
    fn wr_sf(&mut self, r: R, v: Reg, sf: bool, is_zext: bool) {
        if r == ZR {
            return;
        }
        if !sf && !is_zext && v != ZERO {
            if let Some(h) = host_reg(r) {
                self.a.zext_w(h, v);
                return;
            }
            self.forget(r);
            let t = self.t();
            self.a.zext_w(t, v);
            self.a.sd(t, STATE, xoff(r));
            self.pend_add(r, t, Held::Full, false);
        } else {
            self.wr(r, v);
        }
    }

    /// The guest address of the current instruction plus `delta`, as a1 + constant.
    fn pc_rel(&mut self, delta: i64) -> Reg {
        let t = self.t();
        let tmp = self.t();
        self.a.addi_big(t, BPC, self.off + delta, tmp);
        t
    }

    fn exit_with(&mut self, reason: u64) {
        self.a.li(A0, reason as i64);
        self.a.ret();
    }

    /// Branch to guest PC (current instruction + delta).
    /// Branch to guest PC (current instruction + delta) through a chainable exit stub:
    ///
    /// ```text
    ///      a1 = a1 + off + delta          (the target's guest PC)
    ///      [backward branches only: t1 = state.interrupt; bnez t1, U]
    ///   S: j U                  <- linked: `j target`, or `j F` when the target is far
    ///   U: sd a1, pc(a0)        (unchained exit: state.last_exit = U + 4)
    ///      auipc t1, 0
    ///      sd t1, last_exit(a0)
    ///      li a0, 0
    ///      ret
    ///   F: j U                  <- far link: auipc t1, hi(target)
    ///      j U                  <-           jalr zero, lo(target)(t1)
    /// ```
    ///
    /// Linking changes S last, with a single aligned store; F's words are written before and
    /// any mix of their old and new values a hart with a stale instruction cache might see
    /// still ends at U or at the target. So one icache flush per link is enough. Every loop
    /// contains a backward branch (or an indirect one), so testing `state.interrupt` there
    /// makes chained code reach a safe point for signals and invalidation. The translation
    /// stays position independent; only the runtime writes absolute links.
    fn exit_to(&mut self, delta: i64) {
        self.a.addi_big(A1, BPC, self.off + delta, T1);
        let u = self.a.label();
        if delta <= 0 {
            self.a.ld(T1, STATE, OFF_INTERRUPT);
            self.a.bnez(T1, u);
        }
        self.sites.push(Site { word: self.a.pos() as u32, delta: (self.off + delta) as i32 });
        self.a.j(u);
        self.a.bind(u);
        self.a.sd(A1, STATE, OFF_PC);
        self.a.auipc(T1, 0);
        self.a.sd(T1, STATE, OFF_LAST_EXIT);
        self.a.li(A0, exit::BRANCH as i64);
        self.a.ret();
        self.a.j(u);
        self.a.j(u);
    }

    fn store_flags(&mut self, n: Reg, z: Reg, c: Reg, v: Reg) {
        self.a.mv(FLAG_N, n);
        self.a.mv(FLAG_Z, z);
        self.a.mv(FLAG_C, c);
        self.a.mv(FLAG_V, v);
    }

    /// N and Z of a result, straight into the flag registers.
    fn set_nz(&mut self, res: Reg, sf: bool) {
        if sf {
            self.a.srli(FLAG_N, res, 63);
        } else {
            self.a.srliw(FLAG_N, res, 31);
        }
        self.a.seqz(FLAG_Z, res);
    }

    /// Value of a condition as 0/1 in a new temporary.
    fn cond(&mut self, c: Cond) -> Reg {
        let (r, inv) = self.cond_raw(c);
        if TEMPS.contains(&r) {
            if inv {
                self.a.xori(r, r, 1);
            }
            return r;
        }
        let t = self.t();
        if inv {
            self.a.xori(t, r, 1);
        } else {
            self.a.mv(t, r);
        }
        t
    }

    /// Condition value; when `.1` is set the register holds the inverse. The register may be
    /// a flag register (read only).
    fn cond_raw(&mut self, c: Cond) -> (Reg, bool) {
        use Cond::*;
        let inv = matches!(c, Ne | Cc | Pl | Vc | Ls | Ge | Gt);
        match c {
            Eq | Ne => (FLAG_Z, inv),
            Cs | Cc => (FLAG_C, inv),
            Mi | Pl => (FLAG_N, inv),
            Vs | Vc => (FLAG_V, inv),
            Hi | Ls => {
                let t = self.t();
                self.a.andn(t, FLAG_C, FLAG_Z);
                (t, c == Ls)
            }
            Ge | Lt => {
                let t = self.t();
                self.a.xor(t, FLAG_N, FLAG_V);
                (t, inv)
            }
            Gt | Le => {
                let t = self.t();
                self.a.xor(t, FLAG_N, FLAG_V);
                self.a.or(t, t, FLAG_Z);
                (t, inv)
            }
            Al | Nv => {
                let t = self.t();
                self.a.li(t, 1);
                (t, false)
            }
        }
    }

    /// Operand 2 of a shifted-register instruction. For !sf the result is zero-extended.
    fn shifted(&mut self, sf: bool, rm: R, shift: Shift, amount: u8) -> Reg {
        let x = self.rdsf(rm, sf);
        if amount == 0 || x == ZERO {
            return x;
        }
        let amt = amount as u32;
        let t = self.t();
        match (shift, sf) {
            (Shift::Lsl, true) => self.a.slli(t, x, amt),
            (Shift::Lsr, true) => self.a.srli(t, x, amt),
            (Shift::Asr, true) => self.a.srai(t, x, amt),
            (Shift::Ror, true) => self.a.rori(t, x, amt),
            (Shift::Lsl, false) => {
                self.a.slli(t, x, amt + 32);
                self.a.srli(t, t, 32);
            }
            (Shift::Lsr, false) => self.a.srli(t, x, amt),
            (Shift::Asr, false) => {
                self.a.sraiw(t, x, amt);
                self.a.zext_w(t, t);
            }
            (Shift::Ror, false) => {
                self.a.roriw(t, x, amt);
                self.a.zext_w(t, t);
            }
        }
        t
    }

    /// extend(rm) << amount, as a 64-bit value.
    fn extended(&mut self, rm: R, ext: Extend, amount: u8) -> Reg {
        let x = self.rd(rm, Rd::X);
        let t = self.t();
        match ext {
            Extend::Uxtb => self.a.andi(t, x, 0xff),
            Extend::Uxth => self.a.zext_h(t, x),
            Extend::Uxtw => self.a.zext_w(t, x),
            Extend::Uxtx | Extend::Sxtx => self.a.mv(t, x),
            Extend::Sxtb => self.a.sext_b(t, x),
            Extend::Sxth => self.a.sext_h(t, x),
            Extend::Sxtw => self.a.sext_w(t, x),
        }
        if amount != 0 {
            self.a.slli(t, t, amount as u32);
        }
        t
    }

    /// rd = a +/- b, with flags if `s`. `a` and `b` must be zero-extended when !sf and s.
    /// Returns the result register (zero-extended for !sf).
    fn addsub(&mut self, sf: bool, sub: bool, s: bool, a: Reg, b: Reg) -> Reg {
        let res = self.t();
        if !(s && self.need_flags) {
            match (sf, sub) {
                (true, false) => self.a.add(res, a, b),
                (true, true) => self.a.sub(res, a, b),
                (false, false) => self.a.addw(res, a, b),
                (false, true) => self.a.subw(res, a, b),
            }
            if !sf {
                self.a.zext_w(res, res);
            }
            return res;
        }
        // (a and b are guest or temporary registers, never flag registers); only the flags
        // read later are computed
        let (c, v) = (FLAG_C, FLAG_V);
        let (need_c, need_v) = (self.need & F_C != 0, self.need & F_V != 0);
        let u = self.t();
        if sub {
            self.a.sub(res, a, b);
            if need_c {
                self.a.sltu(c, a, b);
                self.a.xori(c, c, 1);
            }
            if need_v {
                self.a.xor(v, a, b);
                self.a.xor(u, a, res);
                self.a.and(v, v, u);
            }
        } else {
            self.a.add(res, a, b);
            if need_c {
                if sf {
                    self.a.sltu(c, res, a);
                } else {
                    self.a.srli(c, res, 32);
                }
            }
            if need_v {
                self.a.xor(v, a, res);
                self.a.xor(u, b, res);
                self.a.and(v, v, u);
            }
        }
        if need_v {
            if sf {
                self.a.srli(v, v, 63);
            } else {
                self.a.srliw(v, v, 31);
            }
        }
        if !sf {
            self.a.zext_w(res, res);
        }
        if self.need & (F_N | F_Z) != 0 {
            self.set_nz(res, sf);
        }
        res
    }

    /// a + b + C (b already inverted for SBC). `a`, `b` zero-extended when !sf.
    fn adc(&mut self, sf: bool, s: bool, a: Reg, b: Reg) -> Reg {
        let cin = FLAG_C;
        let res = self.t();
        if !(s && self.need_flags) {
            self.a.add(res, a, b);
            self.a.add(res, res, cin);
            if !sf {
                self.a.zext_w(res, res);
            }
            return res;
        }
        let c = self.t();
        let v = self.t();
        let u = self.t();
        if sf {
            let t = self.t();
            self.a.add(t, a, b);
            self.a.sltu(c, t, a);
            self.a.add(res, t, cin);
            self.a.sltu(u, res, t);
            self.a.or(c, c, u);
        } else {
            self.a.add(res, a, b);
            self.a.add(res, res, cin);
            self.a.srli(c, res, 32);
        }
        self.a.xor(v, a, res);
        self.a.xor(u, b, res);
        self.a.and(v, v, u);
        if sf {
            self.a.srli(v, v, 63);
        } else {
            self.a.srliw(v, v, 31);
            self.a.zext_w(res, res);
        }
        self.a.mv(FLAG_C, c);
        self.a.mv(FLAG_V, v);
        self.set_nz(res, sf);
        res
    }

    fn logic(&mut self, sf: bool, op: LogicOp, invert: bool, a: Reg, b: Reg) -> Reg {
        let res = self.t();
        match (op, invert) {
            (LogicOp::And | LogicOp::Ands, false) => self.a.and(res, a, b),
            (LogicOp::And | LogicOp::Ands, true) => self.a.andn(res, a, b),
            (LogicOp::Orr, false) => self.a.or(res, a, b),
            (LogicOp::Orr, true) => self.a.orn(res, a, b),
            (LogicOp::Eor, false) => self.a.xor(res, a, b),
            (LogicOp::Eor, true) => self.a.xnor(res, a, b),
        }
        if !sf {
            self.a.zext_w(res, res);
        }
        if op == LogicOp::Ands && self.need_flags {
            self.set_nz(res, sf);
            self.store_flags(FLAG_N, FLAG_Z, ZERO, ZERO);
        }
        res
    }

    fn bitfield(&mut self, sf: bool, op: BfOp, rd: R, rn: R, immr: u32, imms: u32) {
        let ds: u32 = if sf { 64 } else { 32 };
        let x = self.rd(rn, Rd::X);
        let t = self.t();
        // Field extraction/insertion with two shifts on the 64-bit register; for 32 bits the
        // field never reaches above bit 31, so the same arithmetic works.
        let (l, r) = if imms >= immr {
            (63 - imms, 63 - imms + immr)
        } else {
            (63 - imms, 63 - imms - (ds - immr))
        };
        match op {
            BfOp::Ubfm => {
                self.a.slli(t, x, l);
                self.a.srli(t, t, r);
                self.wr(rd, t);
            }
            BfOp::Sbfm => {
                self.a.slli(t, x, l);
                self.a.srai(t, t, r);
                self.wr_sf(rd, t, sf, false);
            }
            BfOp::Bfm => {
                // field bits as positioned by UBFM, mask = the destination bits it covers
                let (lsb, width) = if imms >= immr { (0, imms - immr + 1) } else { (ds - immr, imms + 1) };
                let mask: u64 = if width == 64 { u64::MAX } else { ((1u64 << width) - 1) << lsb };
                self.a.slli(t, x, l);
                self.a.srli(t, t, r);
                let d = self.rd(rd, Rd::X);
                let m = self.t();
                self.a.li(m, mask as i64);
                let o = self.t();
                self.a.andn(o, d, m);
                self.a.or(o, o, t);
                self.wr_sf(rd, o, sf, false);
            }
        }
    }

    /// Compute the address of a load/store. Returns (base register, offset) usable directly
    /// in an RV load/store for each of `n` consecutive elements of `1 << size` bytes, and
    /// the register holding the written-back base, if any.
    fn ls_addr(&mut self, addr: Addr, span: i64) -> (Reg, i64, Option<(R, Reg)>) {
        match addr {
            Addr::Imm { rn, off, wb } => {
                let base = self.rd(rn, Rd::X);
                match wb {
                    Writeback::None => {
                        if fits_i12(off) && fits_i12(off + span) {
                            (base, off, None)
                        } else {
                            let t = self.t();
                            let tmp = self.t();
                            self.a.addi_big(t, base, off, tmp);
                            (t, 0, None)
                        }
                    }
                    Writeback::Pre => {
                        let t = self.t();
                        let tmp = self.t();
                        self.a.addi_big(t, base, off, tmp);
                        (t, 0, Some((rn, t)))
                    }
                    Writeback::Post => {
                        let t = self.t();
                        let tmp = self.t();
                        self.a.addi_big(t, base, off, tmp);
                        (base, 0, Some((rn, t)))
                    }
                }
            }
            Addr::Reg { rn, rm, ext, shift } => {
                let base = self.rd(rn, Rd::X);
                let t = self.t();
                if rm == ZR {
                    return (base, 0, None);
                }
                let m = self.rd(rm, Rd::X);
                match (ext, shift) {
                    (Extend::Uxtx | Extend::Sxtx, 0) => self.a.add(t, base, m),
                    (Extend::Uxtx | Extend::Sxtx, 1) => self.a.sh1add(t, m, base),
                    (Extend::Uxtx | Extend::Sxtx, 2) => self.a.sh2add(t, m, base),
                    (Extend::Uxtx | Extend::Sxtx, 3) => self.a.sh3add(t, m, base),
                    (Extend::Uxtw, s) => {
                        self.a.slli_uw(t, m, s as u32);
                        self.a.add(t, t, base);
                    }
                    (Extend::Sxtw, s) => {
                        self.a.sext_w(t, m);
                        if s != 0 {
                            self.a.slli(t, t, s as u32);
                        }
                        self.a.add(t, t, base);
                    }
                    (_, s) => {
                        // UXTX/SXTX with shift 4 (Q registers); other extends are reserved
                        // encodings the decoder rejects.
                        self.a.slli(t, m, s as u32);
                        self.a.add(t, t, base);
                    }
                }
                (t, 0, None)
            }
            Addr::Literal { off } => {
                let t = self.pc_rel(off);
                (t, 0, None)
            }
        }
    }

    /// dst = the low 5 bits of src in reverse order (fflags <-> FPSR exception bits).
    fn reverse5(&mut self, dst: Reg, src: Reg) {
        let u = self.t();
        self.a.li(dst, 0);
        for k in 0..5u32 {
            self.a.srli(u, src, k);
            self.a.andi(u, u, 1);
            if 4 - k > 0 {
                self.a.slli(u, u, 4 - k);
            }
            self.a.or(dst, dst, u);
        }
    }

    /// Call the SIMD/FP interpreter for one instruction: helper(state, word, pc) -> state.
    /// a1 (block pc) and ra are saved on the host stack around the call.
    fn helper_call(&mut self, word: u32) {
        // The interpreter works on CpuState: store the mapped registers it may read (all of
        // them for a load/store, which may fault: the signal handler then takes CpuState as
        // it is) and the flags (in caller-saved registers), reload what it may write.
        let (rd_, rn_, rm_) = ((word & 31) as R, ((word >> 5) & 31) as R, ((word >> 16) & 31) as R);
        let is_mem = (word >> 25) & 5 == 4;
        let mut reload: [Option<(Reg, i32)>; 2] = [None, None];
        if is_mem {
            for &(g, h) in &MAPPED {
                self.a.sd(h, STATE, xoff(g));
            }
            let base = if rn_ == 31 { SP } else { rn_ };
            reload[0] = host_reg(base).map(|h| (h, xoff(base)));
        } else {
            for (k, g) in [rd_, rn_, rm_].into_iter().enumerate() {
                if g == ZR || (k > 0 && g == rd_) || (k == 2 && g == rn_) {
                    continue;
                }
                if let Some(h) = host_reg(g) {
                    self.a.sd(h, STATE, xoff(g));
                }
            }
            if rd_ != ZR {
                reload[0] = host_reg(rd_).map(|h| (h, xoff(rd_)));
            }
        }
        for &(h, off) in &FLAGS {
            self.a.sd(h, STATE, off);
        }
        self.a.addi(SP_REG, SP_REG, -16);
        self.a.sd(RA, SP_REG, 8);
        self.a.sd(BPC, SP_REG, 0);
        self.a.addi_big(A2, BPC, self.off, T1);
        self.a.li(A1, word as i32 as i64);
        self.a.ld(T0, STATE, OFF_H_SIMD);
        self.a.jalr(RA, T0, 0);
        self.a.ld(BPC, SP_REG, 0);
        self.a.ld(RA, SP_REG, 8);
        self.a.addi(SP_REG, SP_REG, 16);
        for &(h, off) in &FLAGS {
            self.a.ld(h, STATE, off);
        }
        for (h, off) in reload.into_iter().flatten() {
            self.a.ld(h, STATE, off);
        }
    }

    /// Store F0 as the scalar result in V`rd` (upper bits zeroed).
    fn fp_store(&mut self, d: bool, rd: R) {
        let vo = Self::vreg_off(rd);
        self.a.fstore(d, F0, STATE, vo);
        if !d {
            self.a.sw(ZERO, STATE, vo + 4);
        }
        self.a.sd(ZERO, STATE, vo + 8);
    }

    /// Store F0 unless it is a NaN; for a NaN the interpreter redoes the instruction, which
    /// gives A64's NaN propagation (RISC-V always produces the canonical NaN).
    fn fp_result(&mut self, d: bool, rd: R, word: u32) {
        let t = self.t();
        let slow = self.a.label();
        let done = self.a.label();
        self.a.feq(d, t, F0, F0);
        self.a.beqz(t, slow);
        self.fp_store(d, rd);
        self.a.j(done);
        self.a.bind(slow);
        self.helper_call(word);
        self.a.bind(done);
    }

    /// Replicate the low `1 << size` bytes of `x` across 64 bits.
    pub(crate) fn replicate(&mut self, x: Reg, size: u8) -> Reg {
        let t = self.t();
        match size {
            0 => {
                self.a.andi(t, x, 0xff);
                let m = self.t();
                self.a.li(m, 0x0101_0101_0101_0101);
                self.a.mul(t, t, m);
            }
            1 => {
                self.a.zext_h(t, x);
                let m = self.t();
                self.a.li(m, 0x0001_0001_0001_0001);
                self.a.mul(t, t, m);
            }
            2 => {
                let u = self.t();
                self.a.slli(t, x, 32);
                self.a.zext_w(u, x);
                self.a.or(t, t, u);
            }
            _ => self.a.mv(t, x),
        }
        t
    }

    /// Write both halves of a vector register.
    pub(crate) fn vset(&mut self, rd: R, lo: Reg, hi: Reg) {
        let vo = Self::vreg_off(rd);
        self.a.sd(lo, STATE, vo);
        self.a.sd(hi, STATE, vo + 8);
    }

    pub(crate) fn vreg_off(rt: R) -> i32 {
        OFF_VREG + rt as i32 * 16
    }

    /// One element of a load/store at base+off.
    fn ls_one(&mut self, kind: LsKind, size: u8, rt: R, base: Reg, off: i32) {
        let size32 = size as u32;
        match kind {
            LsKind::Load | LsKind::LoadSx64 | LsKind::LoadSx32 => {
                let t = self.t();
                self.a.load(size32, kind != LsKind::Load, t, base, off);
                if kind == LsKind::LoadSx32 {
                    self.a.zext_w(t, t);
                }
                self.wr(rt, t);
                self.ntemp -= 1;
            }
            LsKind::Store => {
                let save = self.ntemp;
                let v = self.rd(rt, Rd::X);
                self.a.store(size32, v, base, off);
                self.ntemp = save;
            }
            LsKind::LoadV => {
                let t = self.t();
                let vo = Self::vreg_off(rt);
                if size == 4 {
                    self.a.ld(t, base, off);
                    self.a.sd(t, STATE, vo);
                    self.a.ld(t, base, off + 8);
                    self.a.sd(t, STATE, vo + 8);
                } else {
                    self.a.load(size32, false, t, base, off);
                    self.a.sd(t, STATE, vo);
                    self.a.sd(ZERO, STATE, vo + 8);
                }
                self.ntemp -= 1;
            }
            LsKind::StoreV => {
                let t = self.t();
                let vo = Self::vreg_off(rt);
                if size == 4 {
                    self.a.ld(t, STATE, vo);
                    self.a.sd(t, base, off);
                    self.a.ld(t, STATE, vo + 8);
                    self.a.sd(t, base, off + 8);
                } else {
                    self.a.ld(t, STATE, vo);
                    self.a.store(size32, t, base, off);
                }
                self.ntemp -= 1;
            }
            LsKind::Prefetch => {}
        }
    }

    fn ldst(&mut self, kind: LsKind, size: u8, rt: R, addr: Addr) {
        if kind == LsKind::Prefetch {
            return;
        }
        let (base, off, wb) = self.ls_addr(addr, 0);
        self.ls_one(kind, size, rt, base, off as i32);
        if let Some((rn, v)) = wb {
            self.wr(rn, v);
        }
    }

    fn ldst_pair(&mut self, kind: LsKind, size: u8, rt: R, rt2: R, addr: Addr) {
        let step = 1i64 << size;
        let (base, off, wb) = self.ls_addr(addr, step + if size == 4 { 8 } else { 0 });
        let is_load = matches!(kind, LsKind::Load | LsKind::LoadSx64 | LsKind::LoadV);
        if is_load && kind != LsKind::LoadV {
            // Load both before writing either: the base register may be one of the targets.
            let t1 = self.t();
            let t2 = self.t();
            let signed = kind == LsKind::LoadSx64;
            self.a.load(size as u32, signed, t1, base, off as i32);
            self.a.load(size as u32, signed, t2, base, (off + step) as i32);
            self.wr(rt, t1);
            self.wr(rt2, t2);
        } else {
            self.ls_one(kind, size, rt, base, off as i32);
            self.ls_one(kind, size, rt2, base, (off + step) as i32);
        }
        if let Some((rn, v)) = wb {
            self.wr(rn, v);
        }
    }

    fn mrs(&mut self, rt: R, reg: SysReg) {
        let t = self.t();
        match reg {
            SysReg::Nzcv => {
                self.a.slli(t, FLAG_N, 1);
                self.a.or(t, t, FLAG_Z);
                self.a.slli(t, t, 1);
                self.a.or(t, t, FLAG_C);
                self.a.slli(t, t, 1);
                self.a.or(t, t, FLAG_V);
                self.a.slli(t, t, 28);
            }
            SysReg::Fpcr => self.a.ld(t, STATE, OFF_FPCR),
            SysReg::Fpsr => {
                // cumulative exception bits live in the host fflags (RISC-V NV DZ OF UF NX =
                // bits 4..0, A64 IOC DZC OFC UFC IXC = bits 0..4); the rest (QC) in the state
                let f = self.t();
                self.a.csrrs(f, 1, ZERO);
                self.reverse5(t, f);
                self.a.ld(f, STATE, OFF_FPSR);
                self.a.or(t, t, f);
            }
            SysReg::TpidrEl0 => self.a.ld(t, STATE, OFF_TPIDR),
            SysReg::TpidrroEl0 => self.a.li(t, 0),
            SysReg::CntvctEl0 => self.a.rdtime(t),
            SysReg::CntfrqEl0 => self.a.ld(t, STATE, OFF_CNTFRQ),
            // DC ZVA block size 2^4 words = 64 bytes, allowed.
            SysReg::DczidEl0 => self.a.li(t, 4),
            // 64-byte I and D cache lines, PIPT I-cache (a typical Cortex-A72 value).
            SysReg::CtrEl0 => self.a.li(t, 0x8444_c004),
            SysReg::Ignored => self.a.li(t, 0),
            SysReg::Id(v) => self.a.li(t, v as i64),
        }
        self.wr(rt, t);
    }

    fn msr(&mut self, reg: SysReg, rt: R) {
        let x = self.rd(rt, Rd::X);
        match reg {
            SysReg::Nzcv => {
                for (bitno, f) in [(31, FLAG_N), (30, FLAG_Z), (29, FLAG_C), (28, FLAG_V)] {
                    self.a.srli(f, x, bitno);
                    self.a.andi(f, f, 1);
                }
            }
            SysReg::Fpcr => {
                // FPCR.RMode (bits 23:22: RN, RP, RM, RZ) -> frm (RNE 0, RUP 3, RDN 2, RTZ 1)
                self.a.sd(x, STATE, OFF_FPCR);
                let (t, m) = (self.t(), self.t());
                self.a.srli(t, x, 22);
                self.a.andi(t, t, 3);
                self.a.slli(t, t, 2);
                self.a.li(m, 0x1230);
                self.a.srl(m, m, t);
                self.a.andi(m, m, 15);
                self.a.csrrw(ZERO, 2, m);
            }
            SysReg::Fpsr => {
                let (t, u) = (self.t(), self.t());
                self.a.andi(u, x, -32);
                self.a.sd(u, STATE, OFF_FPSR);
                self.reverse5(t, x);
                self.a.csrrw(ZERO, 1, t);
            }
            SysReg::TpidrEl0 => self.a.sd(x, STATE, OFF_TPIDR),
            _ => unreachable!(),
        }
    }

    fn ldxr(&mut self, size: u8, rt: R, rn: R, acquire: bool) {
        let addr = self.rd(rn, Rd::X);
        let t = self.t();
        self.a.load(size as u32, false, t, addr, 0);
        if acquire {
            self.a.fence(0b0010, 0b0011); // fence r, rw
        }
        self.a.sd(addr, STATE, OFF_EXCL_ADDR);
        self.a.sd(t, STATE, OFF_EXCL_VAL);
        let s = self.t();
        self.a.li(s, size as i64);
        self.a.sd(s, STATE, OFF_EXCL_SIZE);
        self.wr(rt, t);
    }

    /// STXR as a compare-and-swap against the value LDXR saw (single-copy atomic through
    /// LR/SC). Status 0 = stored, 1 = failed.
    fn stxr(&mut self, size: u8, rs: R, rt: R, rn: R, release: bool) {
        let addr = self.rd(rn, Rd::X);
        let val = self.rd(rt, Rd::X);
        let ea = self.t();
        let exp = self.t();
        let old = self.t();
        let st = self.t();
        let fail = self.a.label();
        let done = self.a.label();
        let retry = self.a.label();
        self.a.ld(ea, STATE, OFF_EXCL_ADDR);
        self.a.bne(ea, addr, fail);
        self.a.ld(exp, STATE, OFF_EXCL_VAL);
        if release {
            self.a.fence(0b0011, 0b0001); // fence rw, w
        }
        match size {
            3 => {
                self.a.bind(retry);
                self.a.lr(true, old, addr, false, false);
                self.a.bne(old, exp, fail);
                self.a.sc(true, st, val, addr, false, false);
                self.a.bnez(st, retry);
            }
            2 => {
                self.a.sext_w(exp, exp);
                self.a.bind(retry);
                self.a.lr(false, old, addr, false, false);
                self.a.bne(old, exp, fail);
                self.a.sc(false, st, val, addr, false, false);
                self.a.bnez(st, retry);
            }
            _ => {
                // Byte/halfword: LR/SC on the aligned word containing it. (ea is free after
                // the address check, st until the SC: they hold the word address and the
                // shift.)
                let aligned = ea;
                let shamt = st;
                let mask = self.t();
                let newv = self.t();
                let f = self.t();
                self.a.andi(aligned, addr, -4);
                self.a.andi(shamt, addr, 3);
                self.a.slli(shamt, shamt, 3);
                self.a.li(mask, if size == 0 { 0xff } else { 0xffff });
                self.a.and(newv, val, mask);
                self.a.sll(newv, newv, shamt);
                self.a.sll(exp, exp, shamt);
                self.a.sll(mask, mask, shamt);
                self.a.bind(retry);
                self.a.lr(false, old, aligned, false, false);
                self.a.and(f, old, mask);
                self.a.zext_w(f, f);
                self.a.bne(f, exp, fail);
                self.a.andn(f, old, mask);
                self.a.or(f, f, newv);
                self.a.sc(false, st, f, aligned, false, false);
                self.a.bnez(st, retry);
            }
        }
        self.a.li(st, 0);
        self.a.j(done);
        self.a.bind(fail);
        self.a.li(st, 1);
        self.a.bind(done);
        self.a.li(ea, -1);
        self.a.sd(ea, STATE, OFF_EXCL_ADDR);
        self.wr(rs, st);
    }

    /// CMP/SUBS/TST (instruction k) followed by B.cond whose flags nobody reads afterwards:
    /// a RISC-V compare-and-branch, no flags. Returns None (nothing emitted) when the pair
    /// is not one of the handled forms, else whether the block ended.
    fn fused(&mut self, first: Inst, second: Inst, map: &mut InsnMap, k: usize) -> Option<bool> {
        use Cond::*;
        let Inst::BCond { cond, off } = second else { return None };
        // the compare's operands: (sf, rd, a, b-operand kind, test (AND) instead of subtract)
        enum B {
            Imm(i64),
            Reg(R, Shift, u8),
        }
        let (sf, rd, rn, b, test) = match first {
            Inst::AddSubImm { sf, sub: true, s: true, rd, rn, imm } => (sf, rd, rn, B::Imm(imm as i64), false),
            Inst::AddSubReg { sf, sub: true, s: true, rd, rn, rm, shift, amount } => (sf, rd, rn, B::Reg(rm, shift, amount), false),
            Inst::LogicImm { sf, op: LogicOp::Ands, rd: ZR, rn, imm } => (sf, ZR, rn, B::Imm(imm as i64), true),
            Inst::LogicReg { sf, op: LogicOp::Ands, invert: false, rd: ZR, rn, rm, shift, amount } => (sf, ZR, rn, B::Reg(rm, shift, amount), true),
            _ => return None,
        };
        if !fusable_cond(cond, test) {
            return None;
        }
        let signed = matches!(cond, Ge | Lt | Gt | Le);
        // operands extended the way the condition compares them (32-bit: zero-extended
        // for unsigned, sign-extended for signed)
        let a = if sf { self.rd(rn, Rd::X) } else { self.rd(rn, if signed { Rd::Ws } else { Rd::Wz }) };
        let bv = match b {
            B::Imm(v) => {
                if v == 0 {
                    ZERO
                } else {
                    let t = self.t();
                    let v = if sf || test { v } else if signed { v as i32 as i64 } else { v as u32 as i64 };
                    self.a.li(t, v);
                    t
                }
            }
            B::Reg(rm, shift, amount) => {
                let x = self.shifted(sf, rm, shift, amount);
                if !sf && signed && x != ZERO {
                    let t = self.t();
                    self.a.sext_w(t, x);
                    t
                } else {
                    x
                }
            }
        };
        let not_taken = self.a.label();
        // the value of the subtraction or AND where the condition or the destination needs it
        let needs_res = test || matches!(cond, Mi | Pl) || rd != ZR;
        let res = if needs_res {
            let r = self.t();
            match (test, sf) {
                (true, _) => self.a.and(r, a, bv),
                (false, true) => self.a.sub(r, a, bv),
                (false, false) => self.a.subw(r, a, bv),
            }
            if test && !sf {
                self.a.sext_w(r, r);
            }
            r
        } else {
            ZERO
        };
        if rd != ZR {
            // SUBS with a destination: decide first (rd may be an operand), then write it
            let c = self.t();
            let inv = match cond {
                Eq | Ne => {
                    self.a.seqz(c, res);
                    cond == Ne
                }
                Cs | Cc => {
                    self.a.sltu(c, a, bv);
                    cond == Cs
                }
                Hi | Ls => {
                    self.a.sltu(c, bv, a);
                    cond == Ls
                }
                Ge | Lt => {
                    self.a.slt(c, a, bv);
                    cond == Ge
                }
                Gt | Le => {
                    self.a.slt(c, bv, a);
                    cond == Le
                }
                _ => {
                    self.a.slti(c, res, 0);
                    cond == Pl
                }
            };
            self.wr_sf(rd, res, sf, false);
            map.push((self.a.pos() as u32, k as u32 + 1));
            self.off += 4;
            if inv {
                self.a.bnez(c, not_taken);
            } else {
                self.a.beqz(c, not_taken);
            }
        } else {
            map.push((self.a.pos() as u32, k as u32 + 1));
            self.off += 4;
            // branch to not_taken when the condition is false
            match cond {
                Eq if test => self.a.bnez(res, not_taken),
                Ne if test => self.a.beqz(res, not_taken),
                Eq => self.a.bne(a, bv, not_taken),
                Ne => self.a.beq(a, bv, not_taken),
                Cs => self.a.bltu(a, bv, not_taken),
                Cc => self.a.bgeu(a, bv, not_taken),
                Hi => self.a.bgeu(bv, a, not_taken),
                Ls => self.a.bltu(bv, a, not_taken),
                Ge => self.a.blt(a, bv, not_taken),
                Lt => self.a.bge(a, bv, not_taken),
                Gt => self.a.bge(bv, a, not_taken),
                Le => self.a.blt(bv, a, not_taken),
                Mi => self.a.bge(res, ZERO, not_taken),
                Pl => self.a.blt(res, ZERO, not_taken),
                _ => unreachable!(),
            }
        }
        self.ntemp = 0;
        self.exit_to(off);
        self.a.bind(not_taken);
        Some(false)
    }

    /// Translate one non-terminating or terminating instruction.
    /// Returns true if the block ends here.
    fn insn(&mut self, word: u32, inst: Inst) -> bool {
        use Inst::*;
        match inst {
            Adr { rd, off } => {
                let t = self.pc_rel(off);
                self.wr(rd, t);
            }
            Adrp { rd, off } => {
                // (pc & !0xfff) + off, relative to the block start
                let pc_in_page = self.page_off + self.off;
                let delta = (pc_in_page & !0xfff) - pc_in_page + off;
                let t = self.pc_rel(delta);
                self.wr(rd, t);
            }
            AddSubImm { sf, sub, s, rd, rn, imm } => {
                // (32-bit without flags: the sum's low half only depends on rn's, and it is
                // zero-extended)
                let a = if !sf && !(s && self.need_flags) { self.rd_lo(rn) } else { self.rdsf(rn, sf) };
                let res;
                if s && self.need_flags {
                    let b = self.t();
                    self.a.li(b, imm as i64);
                    res = self.addsub(sf, sub, s, a, b);
                } else {
                    let t = self.t();
                    let tmp = self.t();
                    let imm = if sub { -(imm as i64) } else { imm as i64 };
                    self.a.addi_big(t, a, imm, tmp);
                    if !sf {
                        self.a.zext_w(t, t);
                    }
                    res = t;
                }
                self.wr(rd, res);
            }
            LogicImm { sf, op, rd, rn, imm } => {
                // (32-bit: the result is zero-extended before it is written or tested)
                let a = if sf { self.rd(rn, Rd::X) } else { self.rd_lo(rn) };
                let res = if fits_i12(imm as i64) || (!sf && fits_i12(imm as i32 as i64)) {
                    let res = self.t();
                    let imm12 = if sf { imm as i64 } else { imm as i32 as i64 } as i32;
                    match op {
                        LogicOp::And | LogicOp::Ands => self.a.andi(res, a, imm12),
                        LogicOp::Orr => self.a.ori(res, a, imm12),
                        LogicOp::Eor => self.a.xori(res, a, imm12),
                    }
                    if !sf {
                        self.a.zext_w(res, res);
                    }
                    if op == LogicOp::Ands && self.need_flags {
                        self.set_nz(res, sf);
                        self.store_flags(FLAG_N, FLAG_Z, ZERO, ZERO);
                    }
                    res
                } else {
                    let b = self.t();
                    self.a.li(b, imm as i64);
                    self.logic(sf, op, false, a, b)
                };
                self.wr(rd, res);
            }
            MovWide { sf, op, rd, imm16, shift } => {
                let v = (imm16 as u64) << shift;
                match op {
                    MovOp::MovZ => {
                        let t = self.t();
                        self.a.li(t, v as i64);
                        self.wr(rd, t);
                    }
                    MovOp::MovN => {
                        let v = if sf { !v } else { !v & 0xffff_ffff };
                        let t = self.t();
                        self.a.li(t, v as i64);
                        self.wr(rd, t);
                    }
                    MovOp::MovK => {
                        let d = self.rd(rd, Rd::X);
                        let m = self.t();
                        let t = self.t();
                        // clear the field (cheaply where it sits at an end of the register)
                        match (shift, sf) {
                            (0, _) => {
                                self.a.srli(t, d, 16);
                                self.a.slli(t, t, 16);
                            }
                            (16, false) => self.a.zext_h(t, d),
                            (48, true) => {
                                self.a.slli(t, d, 16);
                                self.a.srli(t, t, 16);
                            }
                            _ => {
                                self.a.li(m, (0xffffu64 << shift) as i64);
                                self.a.andn(t, d, m);
                            }
                        }
                        if v != 0 {
                            if v < 2048 {
                                self.a.ori(t, t, v as i32);
                            } else {
                                self.a.li(m, v as i64);
                                self.a.or(t, t, m);
                            }
                        }
                        self.wr_sf(rd, t, sf, shift == 16 && !sf);
                    }
                }
            }
            Bitfield { sf, op, rd, rn, immr, imms } => self.bitfield(sf, op, rd, rn, immr as u32, imms as u32),
            Extr { sf, rd, rn, rm, lsb } => {
                let lsb = lsb as u32;
                let res = self.t();
                if sf {
                    let m = self.rd(rm, Rd::X);
                    if lsb == 0 {
                        self.a.mv(res, m);
                    } else if rn == rm {
                        self.a.rori(res, m, lsb);
                    } else {
                        let n = self.rd(rn, Rd::X);
                        let u = self.t();
                        self.a.srli(res, m, lsb);
                        self.a.slli(u, n, 64 - lsb);
                        self.a.or(res, res, u);
                    }
                } else if rn == rm && lsb != 0 {
                    // ROR (immediate)
                    let m = self.rd_lo(rm);
                    self.a.roriw(res, m, lsb);
                    self.a.zext_w(res, res);
                } else {
                    let m = self.rd(rm, Rd::Wz);
                    if lsb == 0 {
                        self.a.mv(res, m);
                    } else {
                        let n = self.rd(rn, Rd::X);
                        let u = self.t();
                        self.a.srli(res, m, lsb);
                        self.a.slli(u, n, 32 - lsb);
                        self.a.or(res, res, u);
                        self.a.zext_w(res, res);
                    }
                }
                self.wr(rd, res);
            }

            B { off, link } => {
                if link {
                    let t = self.pc_rel(4);
                    self.wr(30, t);
                }
                self.exit_to(off);
                return true;
            }
            BCond { cond, off } => {
                if matches!(cond, Cond::Al | Cond::Nv) {
                    self.exit_to(off);
                    return true;
                }
                let (c, inv) = self.cond_raw(cond);
                let not_taken = self.a.label();
                if inv {
                    self.a.bnez(c, not_taken);
                } else {
                    self.a.beqz(c, not_taken);
                }
                let save = self.ntemp;
                self.exit_to(off);
                self.ntemp = save;
                self.a.bind(not_taken);
                return false;
            }
            Cbz { sf, nz, rt, off } => {
                let x = self.rdsf(rt, sf);
                let not_taken = self.a.label();
                if nz {
                    self.a.beqz(x, not_taken);
                } else {
                    self.a.bnez(x, not_taken);
                }
                let save = self.ntemp;
                self.exit_to(off);
                self.ntemp = save;
                self.a.bind(not_taken);
                return false;
            }
            Tbz { nz, rt, bit, off } => {
                let x = self.rd(rt, Rd::X);
                let t = self.t();
                self.a.srli(t, x, bit as u32);
                self.a.andi(t, t, 1);
                let not_taken = self.a.label();
                if nz {
                    self.a.beqz(t, not_taken);
                } else {
                    self.a.bnez(t, not_taken);
                }
                let save = self.ntemp;
                self.exit_to(off);
                self.ntemp = save;
                self.a.bind(not_taken);
                return false;
            }
            BrReg { kind, rn } => {
                let mut x = self.rd(rn, Rd::X);
                if kind == BrKind::Blr && host_reg(rn).is_some() {
                    // BLR X30: the link write must not change the target
                    let t = self.t();
                    self.a.mv(t, x);
                    x = t;
                }
                self.a.sd(x, STATE, OFF_PC);
                if kind == BrKind::Blr {
                    let t = self.pc_rel(4);
                    self.wr(30, t);
                }
                // Inline lookup in the thread's table: jump straight to the target's
                // translation when it is there (and no interrupt is pending).
                let (tab, slot, e) = (self.t(), self.t(), self.t());
                let out = self.a.label();
                self.a.ld(e, STATE, OFF_INTERRUPT);
                self.a.bnez(e, out);
                self.a.ld(tab, STATE, OFF_FAST_TABLE);
                self.a.beqz(tab, out);
                // slot = ((x >> 2) % (1 << FAST_BITS)) * 16
                self.a.slli(slot, x, 62 - FAST_BITS);
                self.a.srli(slot, slot, 60 - FAST_BITS);
                self.a.andi(slot, slot, -16);
                self.a.add(slot, slot, tab);
                self.a.ld(e, slot, 0);
                self.a.bne(e, x, out);
                self.a.ld(e, slot, 8);
                self.a.mv(A1, x);
                self.a.jalr(ZERO, e, 0);
                self.a.bind(out);
                self.exit_with(exit::BRANCH);
                return true;
            }
            Svc { imm } => {
                let t = self.pc_rel(4);
                self.a.sd(t, STATE, OFF_PC);
                self.a.li(t, imm as i64);
                self.a.sd(t, STATE, OFF_EXIT_INFO);
                self.exit_with(exit::SVC);
                return true;
            }
            Brk { imm } => {
                let t = self.pc_rel(0);
                self.a.sd(t, STATE, OFF_PC);
                self.a.li(t, imm as i64);
                self.a.sd(t, STATE, OFF_EXIT_INFO);
                self.exit_with(exit::BRK);
                return true;
            }
            Nop => {}
            Barrier(b) => match b {
                crate::a64::decode::Barrier::Clrex => {
                    let t = self.t();
                    self.a.li(t, -1);
                    self.a.sd(t, STATE, OFF_EXCL_ADDR);
                }
                crate::a64::decode::Barrier::Isb => {}
                _ => self.a.fence_rw_rw(),
            },
            Mrs { rt, reg } => self.mrs(rt, reg),
            Msr { reg, rt } => self.msr(reg, rt),
            Cache { op, rt } => match op {
                CacheOp::DcZva => {
                    let x = self.rd(rt, Rd::X);
                    let t = self.t();
                    self.a.andi(t, x, -64);
                    for k in 0..8 {
                        self.a.sd(ZERO, t, k * 8);
                    }
                }
                CacheOp::DcClean => {}
                CacheOp::IcIvau => {
                    // let the runtime drop translations of the line's page
                    let x = self.rd(rt, Rd::X);
                    self.a.sd(x, STATE, OFF_EXIT_INFO);
                    let t = self.pc_rel(4);
                    self.a.sd(t, STATE, OFF_PC);
                    self.exit_with(exit::SYNC);
                    return true;
                }
            },

            LogicReg { op: LogicOp::Orr, invert: false, rn: ZR, amount: 0, sf, rd, rm, .. } => {
                // MOV: a load or a zero-extension straight into the destination
                let v = self.rdsf(rm, sf);
                self.wr(rd, v);
            }
            LogicReg { sf, op, invert, rd, rn, rm, shift, amount } => {
                // (32-bit: `logic` zero-extends the result, so the operands' upper halves
                // do not matter)
                let (a, b) = if sf {
                    (self.rd(rn, Rd::X), self.shifted(true, rm, shift, amount))
                } else {
                    (self.rd_lo(rn), self.shifted_lo(rm, shift, amount))
                };
                let res = self.logic(sf, op, invert, a, b);
                self.wr(rd, res);
            }
            AddSubReg { sf, sub, s, rd, rn, rm, shift, amount } => {
                // (32-bit without flags: ADDW/SUBW only read the operands' low halves)
                let (a, b) = if !sf && !(s && self.need_flags) {
                    (self.rd_lo(rn), self.shifted_lo(rm, shift, amount))
                } else {
                    (self.rdsf(rn, sf), self.shifted(sf, rm, shift, amount))
                };
                let res = self.addsub(sf, sub, s, a, b);
                self.wr(rd, res);
            }
            AddSubExt { sf, sub, s, rd, rn, rm, ext, amount } => {
                let a = self.rdsf(rn, sf);
                let b = self.extended(rm, ext, amount);
                if !sf {
                    self.a.zext_w(b, b);
                }
                let res = self.addsub(sf, sub, s, a, b);
                self.wr(rd, res);
            }
            AddSubCarry { sf, sub, s, rd, rn, rm } => {
                let a = self.rdsf(rn, sf);
                let mut b = self.rdsf(rm, sf);
                if sub {
                    let t = self.t();
                    self.a.not(t, b);
                    if !sf {
                        self.a.zext_w(t, t);
                    }
                    b = t;
                }
                let res = self.adc(sf, s, a, b);
                self.wr(rd, res);
            }
            CondCmp { sf, neg, rn, rm, imm, nzcv, cond } => {
                if !self.need_flags {
                    return false; // only effect is on flags nobody reads
                }
                let c = self.cond(cond);
                let a = self.rdsf(rn, sf);
                let b = match imm {
                    Some(i) => {
                        let t = self.t();
                        self.a.li(t, i as i64);
                        t
                    }
                    None => self.rdsf(rm, sf),
                };
                // Compute the comparison's flags into the state, then fix them up where the
                // condition was false.
                let save_need = (self.need_flags, self.need);
                self.need_flags = true;
                self.need = F_ALL;
                self.addsub(sf, !neg, true, a, b);
                (self.need_flags, self.need) = save_need;
                let nc = self.t();
                self.a.xori(nc, c, 1);
                for (k, f) in [(3, FLAG_N), (2, FLAG_Z), (1, FLAG_C), (0, FLAG_V)] {
                    if (nzcv >> k) & 1 == 1 {
                        self.a.or(f, f, nc);
                    } else {
                        self.a.and(f, f, c);
                    }
                }
            }
            CondSel { sf, op, rd, rn, rm, cond } => {
                let c = self.cond(cond);
                let n = self.rd(rn, Rd::X);
                let m = self.rd(rm, Rd::X);
                let m2 = self.t();
                match op {
                    CselOp::Csel => self.a.mv(m2, m),
                    CselOp::Csinc => self.a.addi(m2, m, 1),
                    CselOp::Csinv => self.a.not(m2, m),
                    CselOp::Csneg => self.a.neg(m2, m),
                }
                // res = c ? n : m2  ==  m2 ^ ((n ^ m2) & -c)
                let mask = self.t();
                let res = self.t();
                self.a.neg(mask, c);
                self.a.xor(res, n, m2);
                self.a.and(res, res, mask);
                self.a.xor(res, res, m2);
                self.wr_sf(rd, res, sf, false);
            }
            Dp1 { sf, op, rd, rn } => {
                let x = self.rd(rn, Rd::X);
                let t = self.t();
                match (op, sf) {
                    (Dp1Op::Clz, true) => self.a.clz(t, x),
                    (Dp1Op::Clz, false) => self.a.clzw(t, x),
                    (Dp1Op::Cls, true) => {
                        self.a.srai(t, x, 63);
                        self.a.xor(t, t, x);
                        self.a.clz(t, t);
                        self.a.addi(t, t, -1);
                    }
                    (Dp1Op::Cls, false) => {
                        self.a.sraiw(t, x, 31);
                        self.a.xor(t, t, x);
                        self.a.clzw(t, t);
                        self.a.addi(t, t, -1);
                    }
                    (Dp1Op::Rev, true) => self.a.rev8(t, x),
                    (Dp1Op::Rev, false) => {
                        self.a.rev8(t, x);
                        self.a.srli(t, t, 32);
                    }
                    (Dp1Op::Rev32, _) => {
                        self.a.rev8(t, x);
                        self.a.rori(t, t, 32);
                    }
                    (Dp1Op::Rev16, _) => {
                        // swap the bytes of each halfword
                        let m = self.t();
                        let u = self.t();
                        self.a.li(m, 0x00ff_00ff_00ff_00ff);
                        self.a.srli(u, x, 8);
                        self.a.and(u, u, m);
                        self.a.and(t, x, m);
                        self.a.slli(t, t, 8);
                        self.a.or(t, t, u);
                    }
                    (Dp1Op::Rbit, _) => {
                        // byte reverse, then reverse the bits within each byte
                        let m = self.t();
                        let u = self.t();
                        self.a.rev8(t, x);
                        for (sh, pat) in [(4u32, 0x0f0f_0f0f_0f0f_0f0fu64), (2, 0x3333_3333_3333_3333), (1, 0x5555_5555_5555_5555)] {
                            self.a.li(m, pat as i64);
                            self.a.srli(u, t, sh);
                            self.a.and(u, u, m);
                            self.a.and(t, t, m);
                            self.a.slli(t, t, sh);
                            self.a.or(t, t, u);
                        }
                        if !sf {
                            self.a.srli(t, t, 32);
                        }
                    }
                }
                self.wr_sf(rd, t, sf, false);
            }
            Dp2 { sf, op, rd, rn, rm } => {
                let a = self.rdsf(rn, sf);
                let b = self.rdsf(rm, sf);
                let t = self.t();
                match (op, sf) {
                    (Dp2Op::Udiv | Dp2Op::Sdiv, _) => {
                        // A64 returns 0 for division by zero, RISC-V all ones: mask it.
                        let m = self.t();
                        match (op, sf) {
                            (Dp2Op::Udiv, true) => self.a.divu(t, a, b),
                            (Dp2Op::Udiv, false) => self.a.divuw(t, a, b),
                            (Dp2Op::Sdiv, true) => self.a.div(t, a, b),
                            _ => self.a.divw(t, a, b),
                        }
                        self.a.snez(m, b);
                        self.a.neg(m, m);
                        self.a.and(t, t, m);
                    }
                    (Dp2Op::Lslv, true) => self.a.sll(t, a, b),
                    (Dp2Op::Lsrv, true) => self.a.srl(t, a, b),
                    (Dp2Op::Asrv, true) => self.a.sra(t, a, b),
                    (Dp2Op::Rorv, true) => self.a.ror(t, a, b),
                    (Dp2Op::Lslv, false) => self.a.sllw(t, a, b),
                    (Dp2Op::Lsrv, false) => self.a.srlw(t, a, b),
                    (Dp2Op::Asrv, false) => self.a.sraw(t, a, b),
                    (Dp2Op::Rorv, false) => self.a.rorw(t, a, b),
                }
                self.wr_sf(rd, t, sf, false);
            }
            Dp3 { sf, op, rd, rn, rm, ra } => {
                let t = self.t();
                match op {
                    Dp3Op::Madd | Dp3Op::Msub => {
                        let n = self.rd(rn, Rd::X);
                        let m = self.rd(rm, Rd::X);
                        let acc = self.rd(ra, Rd::X);
                        self.a.mul(t, n, m);
                        if op == Dp3Op::Madd {
                            self.a.add(t, acc, t);
                        } else {
                            self.a.sub(t, acc, t);
                        }
                    }
                    Dp3Op::Smaddl | Dp3Op::Smsubl | Dp3Op::Umaddl | Dp3Op::Umsubl => {
                        let how = if matches!(op, Dp3Op::Smaddl | Dp3Op::Smsubl) { Rd::Ws } else { Rd::Wz };
                        let n = self.rd(rn, how);
                        let m = self.rd(rm, how);
                        let acc = self.rd(ra, Rd::X);
                        self.a.mul(t, n, m);
                        if matches!(op, Dp3Op::Smaddl | Dp3Op::Umaddl) {
                            self.a.add(t, acc, t);
                        } else {
                            self.a.sub(t, acc, t);
                        }
                    }
                    Dp3Op::Smulh | Dp3Op::Umulh => {
                        let n = self.rd(rn, Rd::X);
                        let m = self.rd(rm, Rd::X);
                        if op == Dp3Op::Smulh {
                            self.a.mulh(t, n, m);
                        } else {
                            self.a.mulhu(t, n, m);
                        }
                    }
                }
                self.wr_sf(rd, t, sf, false);
            }

            LdSt { kind, size, rt, addr } => self.ldst(kind, size, rt, addr),
            LdStPair { kind, size, rt, rt2, addr } => self.ldst_pair(kind, size, rt, rt2, addr),
            LdXr { size, rt, rn, acquire } => self.ldxr(size, rt, rn, acquire),
            StXr { size, rs, rt, rn, release } => self.stxr(size, rs, rt, rn, release),
            LdAr { size, rt, rn } => {
                let addr = self.rd(rn, Rd::X);
                let t = self.t();
                self.a.load(size as u32, false, t, addr, 0);
                self.a.fence(0b0010, 0b0011);
                self.wr(rt, t);
            }
            StLr { size, rt, rn } => {
                let addr = self.rd(rn, Rd::X);
                let v = self.rd(rt, Rd::X);
                self.a.fence(0b0011, 0b0001);
                self.a.store(size as u32, v, addr, 0);
            }

            VDupGen { q, size, rd, rn } => {
                let x = self.rd(rn, Rd::X);
                let t = self.replicate(x, size);
                self.vset(rd, t, if q { t } else { ZERO });
            }
            VDupElem { q, size, rd, rn, index } => {
                let t = self.t();
                self.a.load(size as u32, false, t, STATE, Self::vreg_off(rn) + ((index as i32) << size));
                let r = self.replicate(t, size);
                self.vset(rd, r, if q { r } else { ZERO });
            }
            VInsGen { size, rd, index, rn } => {
                let x = self.rd(rn, Rd::X);
                self.a.store(size as u32, x, STATE, Self::vreg_off(rd) + ((index as i32) << size));
            }
            VInsElem { size, rd, di, rn, si } => {
                let t = self.t();
                self.a.load(size as u32, false, t, STATE, Self::vreg_off(rn) + ((si as i32) << size));
                self.a.store(size as u32, t, STATE, Self::vreg_off(rd) + ((di as i32) << size));
            }
            VMovToGen { size, signed, sf, rd, rn, index } => {
                let t = self.t();
                self.a.load(size as u32, signed, t, STATE, Self::vreg_off(rn) + ((index as i32) << size));
                self.wr_sf(rd, t, sf, !signed);
            }
            VMovImm { q, op, rd, imm } => {
                let m = self.t();
                self.a.li(m, imm as i64);
                let vo = Self::vreg_off(rd);
                let halves = if q { 2 } else { 1 };
                for h in 0..halves {
                    match op {
                        VImmOp::Set => self.a.sd(m, STATE, vo + 8 * h),
                        VImmOp::Orr | VImmOp::Bic => {
                            let d = self.t();
                            self.a.ld(d, STATE, vo + 8 * h);
                            if op == VImmOp::Orr {
                                self.a.or(d, d, m);
                            } else {
                                self.a.andn(d, d, m);
                            }
                            self.a.sd(d, STATE, vo + 8 * h);
                            self.ntemp -= 1;
                        }
                    }
                }
                if !q {
                    self.a.sd(ZERO, STATE, vo + 8);
                }
            }
            VLogic { q, op, rd, rn, rm } => {
                let halves = if q { 2 } else { 1 };
                let (n, m, d, r) = (self.t(), self.t(), self.t(), self.t());
                for h in 0..halves {
                    self.a.ld(n, STATE, Self::vreg_off(rn) + 8 * h);
                    self.a.ld(m, STATE, Self::vreg_off(rm) + 8 * h);
                    match op {
                        VLogicOp::And => self.a.and(r, n, m),
                        VLogicOp::Bic => self.a.andn(r, n, m),
                        VLogicOp::Orr => self.a.or(r, n, m),
                        VLogicOp::Orn => self.a.orn(r, n, m),
                        VLogicOp::Eor => self.a.xor(r, n, m),
                        VLogicOp::Bsl | VLogicOp::Bit | VLogicOp::Bif => {
                            // result = (sel & a) | (~sel & b)
                            self.a.ld(d, STATE, Self::vreg_off(rd) + 8 * h);
                            let (sel, a, b) = match op {
                                VLogicOp::Bsl => (d, n, m),
                                VLogicOp::Bit => (m, n, d),
                                _ => (m, d, n),
                            };
                            self.a.and(r, a, sel);
                            self.a.andn(b, b, sel);
                            self.a.or(r, r, b);
                        }
                    }
                    self.a.sd(r, STATE, Self::vreg_off(rd) + 8 * h);
                }
                if !q {
                    self.a.sd(ZERO, STATE, Self::vreg_off(rd) + 8);
                }
            }
            FmovGen { to_fp, size, top, rd, rn } => {
                if to_fp {
                    let x = self.rd(rn, if size == 2 { Rd::Wz } else { Rd::X });
                    let vo = Self::vreg_off(rd);
                    if top {
                        self.a.sd(x, STATE, vo + 8);
                    } else {
                        self.a.sd(x, STATE, vo);
                        self.a.sd(ZERO, STATE, vo + 8);
                    }
                } else {
                    let t = self.t();
                    let vo = Self::vreg_off(rn) + if top { 8 } else { 0 };
                    self.a.load(size as u32, false, t, STATE, vo);
                    self.wr(rd, t);
                }
            }
            FmovReg { size, rd, rn } => {
                let t = self.t();
                self.a.load(size as u32, false, t, STATE, Self::vreg_off(rn));
                self.a.sd(t, STATE, Self::vreg_off(rd));
                self.a.sd(ZERO, STATE, Self::vreg_off(rd) + 8);
            }

            Helper { word } => {
                if !self.simd_native(word) {
                    self.helper_call(word);
                }
            }

            FArith { d, op, rd, rn, rm, word } => {
                self.a.fload(d, F1, STATE, Self::vreg_off(rn));
                self.a.fload(d, F2, STATE, Self::vreg_off(rm));
                match op {
                    FArithOp::Add => self.a.fadd(d, F0, F1, F2),
                    FArithOp::Sub => self.a.fsub(d, F0, F1, F2),
                    FArithOp::Mul => self.a.fmul(d, F0, F1, F2),
                    FArithOp::Div => self.a.fdiv(d, F0, F1, F2),
                    FArithOp::Nmul => {
                        self.a.fmul(d, F0, F1, F2);
                        self.a.fsgnjn(d, F0, F0, F0);
                    }
                }
                self.fp_result(d, rd, word);
            }
            FMadd { d, rvop, rd, rn, rm, ra, word } => {
                self.a.fload(d, F1, STATE, Self::vreg_off(rn));
                self.a.fload(d, F2, STATE, Self::vreg_off(rm));
                self.a.fload(d, F3, STATE, Self::vreg_off(ra));
                self.a.fma(rvop, d, F0, F1, F2, F3);
                self.fp_result(d, rd, word);
            }
            FSqrt { d, rd, rn, word } => {
                self.a.fload(d, F1, STATE, Self::vreg_off(rn));
                self.a.fsqrt(d, F0, F1);
                self.fp_result(d, rd, word);
            }
            FCvtPrec { to_d, rd, rn, word } => {
                self.a.fload(!to_d, F1, STATE, Self::vreg_off(rn));
                self.a.fcvt_fp(to_d, F0, F1);
                self.fp_result(to_d, rd, word);
            }
            FAbsNeg { d, neg, rd, rn } => {
                let t = self.t();
                let m = self.t();
                self.a.load(if d { 3 } else { 2 }, false, t, STATE, Self::vreg_off(rn));
                self.a.li(m, if d { i64::MIN } else { 0x8000_0000 });
                if neg {
                    self.a.xor(t, t, m);
                } else {
                    self.a.andn(t, t, m);
                }
                self.vset(rd, t, ZERO);
            }
            FMovImm { d: _, rd, imm } => {
                let t = self.t();
                self.a.li(t, imm as i64);
                self.vset(rd, t, ZERO);
            }
            FCsel { d, rd, rn, rm, cond } => {
                let c = self.cond(cond);
                let (n, m, mask) = (self.t(), self.t(), self.t());
                let size = if d { 3 } else { 2 };
                self.a.load(size, false, n, STATE, Self::vreg_off(rn));
                self.a.load(size, false, m, STATE, Self::vreg_off(rm));
                self.a.neg(mask, c);
                self.a.xor(n, n, m);
                self.a.and(n, n, mask);
                self.a.xor(n, n, m);
                self.vset(rd, n, ZERO);
            }
            FCmp { d, rn, rm, zero, signal } => {
                if !self.need_flags {
                    if signal {
                        // keep the invalid-operation flag for FCMPE on NaNs
                        self.a.fload(d, F1, STATE, Self::vreg_off(rn));
                        self.a.flt(d, ZERO, F1, F1);
                    }
                    return false;
                }
                self.a.fload(d, F1, STATE, Self::vreg_off(rn));
                if zero {
                    self.a.fmv_f(d, F2, ZERO);
                } else {
                    self.a.fload(d, F2, STATE, Self::vreg_off(rm));
                }
                let (n, z, c, v) = (self.t(), self.t(), self.t(), self.t());
                let unordered = self.a.label();
                let done = self.a.label();
                self.a.feq(d, n, F1, F1);
                self.a.feq(d, z, F2, F2);
                self.a.and(n, n, z);
                self.a.beqz(n, unordered);
                self.a.flt(d, n, F1, F2);
                self.a.feq(d, z, F1, F2);
                self.a.xori(c, n, 1);
                self.a.li(v, 0);
                self.a.j(done);
                self.a.bind(unordered);
                if signal {
                    self.a.flt(d, ZERO, F1, F2); // raises invalid for any NaN
                }
                self.a.li(n, 0);
                self.a.li(z, 0);
                self.a.li(c, 1);
                self.a.li(v, 1);
                self.a.bind(done);
                self.store_flags(n, z, c, v);
            }
            FToInt { d, sf, unsigned, rv_rm, rd, rn } => {
                let (t, ok) = (self.t(), self.t());
                self.a.fload(d, F1, STATE, Self::vreg_off(rn));
                self.a.feq(d, ok, F1, F1);
                self.a.fcvt_to_int(d, sf, unsigned, t, F1, rv_rm);
                // A64 converts NaN to 0 (RISC-V gives the largest value)
                self.a.neg(ok, ok);
                self.a.and(t, t, ok);
                self.wr_sf(rd, t, sf, false);
            }
            IntToF { d, sf, unsigned, rd, rn } => {
                let x = self.rd(rn, Rd::X);
                self.a.fcvt_from_int(d, sf, unsigned, F0, x);
                self.fp_store(d, rd);
            }

            Undefined => {
                let t = self.pc_rel(0);
                self.a.sd(t, STATE, OFF_PC);
                self.a.li(t, word as i64);
                self.a.sd(t, STATE, OFF_EXIT_INFO);
                self.exit_with(exit::UNDEF);
                return true;
            }
        }
        false
    }
}

pub const F_N: u8 = 8;
pub const F_Z: u8 = 4;
pub const F_C: u8 = 2;
pub const F_V: u8 = 1;
pub const F_ALL: u8 = 15;

fn cond_flags(c: Cond) -> u8 {
    use Cond::*;
    match c {
        Eq | Ne => F_Z,
        Cs | Cc => F_C,
        Mi | Pl => F_N,
        Vs | Vc => F_V,
        Hi | Ls => F_C | F_Z,
        Ge | Lt => F_N | F_V,
        Gt | Le => F_N | F_V | F_Z,
        Al | Nv => 0,
    }
}

/// The flags an instruction reads.
fn flag_reads(i: &Inst) -> u8 {
    match *i {
        Inst::BCond { cond, .. } | Inst::CondSel { cond, .. } | Inst::CondCmp { cond, .. } | Inst::FCsel { cond, .. } => cond_flags(cond),
        Inst::AddSubCarry { .. } => F_C,
        Inst::Mrs { reg: SysReg::Nzcv, .. } => F_ALL,
        // interpreted scalar FP (FCCMP, FCSEL) uses the flags; vector instructions do not
        Inst::Helper { word } => {
            if (word >> 24) & 0x5f == 0x1e {
                F_ALL
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// The offset of a conditional branch.
fn branch_off(i: &Inst) -> i64 {
    match *i {
        Inst::BCond { off, .. } | Inst::Cbz { off, .. } | Inst::Tbz { off, .. } | Inst::B { off, .. } => off,
        _ => 0,
    }
}

/// The flags the code at `pc` may read before it writes them (a short forward scan that
/// follows unconditional branches; all of them when that is not known within the scan).
/// Calls and returns end the flags' lifetime (AAPCS64 does not preserve them).
/// Only addresses `ok` accepts are read.
fn flags_live_at(mut pc: u64, fetch: &dyn Fn(u64) -> Option<u32>, ok: &dyn Fn(u64) -> bool) -> u8 {
    let mut needed = 0u8;
    for _ in 0..32 {
        if !ok(pc) {
            return F_ALL;
        }
        let Some(w) = fetch(pc) else { return needed | F_ALL };
        let mut inst = decode_native(w);
        if inst == Inst::Undefined {
            // SIMD and FP instructions the interpreter handles (scalar FP may use the flags);
            // anything else ends the scan
            if (w >> 25) & 7 == 7 && (w >> 24) & 0x5f != 0x1e {
                pc = pc.wrapping_add(4);
                continue;
            }
            inst = decode(w);
        }
        needed |= flag_reads(&inst);
        if inst.writes_flags() {
            return needed;
        }
        match inst {
            Inst::B { off, link: false } => {
                pc = pc.wrapping_add(off as u64);
                continue;
            }
            // A call or a return: the procedure call standard keeps no flags across it
            Inst::B { link: true, .. } | Inst::BrReg { kind: BrKind::Blr | BrKind::Ret, .. } => return needed,
            _ if inst.ends_block() || is_cond_exit(&inst) || matches!(inst, Inst::Svc { .. }) => return F_ALL,
            _ => {}
        }
        pc = pc.wrapping_add(4);
    }
    F_ALL
}

/// The conditions `Tr::fused` turns into a compare-and-branch (after a TST: only Z and N).
fn fusable_cond(c: Cond, test: bool) -> bool {
    use Cond::*;
    !matches!(c, Vs | Vc | Al | Nv) && (!test || matches!(c, Eq | Ne | Mi | Pl))
}

/// The registers a CMP/TST (without a destination) that `Tr::fused` handles reads, if it
/// handles it with the branch `br`.
fn cmp_sources(i: &Inst, br: &Inst) -> Option<[R; 2]> {
    let Inst::BCond { cond, .. } = *br else { return None };
    let test = matches!(i, Inst::LogicImm { .. } | Inst::LogicReg { .. });
    if !fusable_cond(cond, test) {
        return None;
    }
    match *i {
        Inst::AddSubImm { sub: true, s: true, rd: ZR, rn, .. } | Inst::LogicImm { op: LogicOp::Ands, rd: ZR, rn, .. } => Some([rn, rn]),
        Inst::AddSubReg { sub: true, s: true, rd: ZR, rn, rm, .. } | Inst::LogicReg { op: LogicOp::Ands, invert: false, rd: ZR, rn, rm, .. } => Some([rn, rm]),
        _ => None,
    }
}

/// The destination of an ALU instruction that cannot fault and neither reads nor writes
/// the flags.
fn simple_dest(i: &Inst) -> Option<R> {
    match *i {
        Inst::AddSubImm { s: false, rd, .. } | Inst::AddSubReg { s: false, rd, .. } | Inst::AddSubExt { s: false, rd, .. } => Some(rd),
        Inst::LogicImm { op, rd, .. } | Inst::LogicReg { op, rd, .. } if op != LogicOp::Ands => Some(rd),
        Inst::MovWide { rd, .. } | Inst::Bitfield { rd, .. } | Inst::Extr { rd, .. } | Inst::Adr { rd, .. } | Inst::Adrp { rd, .. } => Some(rd),
        Inst::Dp1 { rd, .. } | Inst::Dp2 { rd, .. } | Inst::Dp3 { rd, .. } => Some(rd),
        _ => None,
    }
}

/// A conditional branch: the block continues after it (the taken path exits).
fn is_cond_exit(i: &Inst) -> bool {
    match *i {
        Inst::BCond { cond, .. } => !matches!(cond, Cond::Al | Cond::Nv),
        Inst::Cbz { .. } | Inst::Tbz { .. } => true,
        _ => false,
    }
}

/// Reusable buffers for translating blocks (allocation is slow on the target: one
/// translator per thread keeps translation allocation-free).
#[derive(Default)]
pub struct Translator {
    asm: Asm,
    words: Vec<u32>,
    insts: Vec<Inst>,
    need: Vec<u8>,
    live_after: Vec<u8>,
    /// Look at branch targets' code to find flags that are dead there (off for code the
    /// guest may rewrite: the target's code is not part of this block's key).
    pub lookahead: bool,
    pub map: InsnMap,
    pub n_insns: u32,
    /// The exit stubs of the last translation (see `Tr::sites`).
    pub sites: Vec<Site>,
    /// The guest addresses the last translation read: [pc - fetch_lo, pc + fetch_hi).
    pub fetch_lo: u32,
    pub fetch_hi: u32,
}

impl Translator {
    pub fn new() -> Self {
        Translator {
            asm: Asm::new(),
            words: Vec::with_capacity(MAX_BLOCK_INSNS),
            insts: Vec::with_capacity(MAX_BLOCK_INSNS),
            need: Vec::with_capacity(MAX_BLOCK_INSNS),
            live_after: Vec::with_capacity(MAX_BLOCK_INSNS),
            lookahead: true,
            map: Vec::with_capacity(MAX_BLOCK_INSNS),
            n_insns: 0,
            sites: Vec::with_capacity(16),
            fetch_lo: 0,
            fetch_hi: 0,
        }
    }

    /// The host code of the last translation.
    pub fn code(&self) -> &[u32] {
        &self.asm.code
    }

    /// The last guest instruction of the last translation.
    pub fn last_inst(&self) -> Option<Inst> {
        self.insts.last().copied()
    }

    /// Translate the block starting at `pc` (see `translate_block`). The result is in
    /// `code()`, `map` and `n_insns`; returns false if the first instruction cannot be
    /// fetched.
    pub fn translate(&mut self, pc: u64, fetch: &dyn Fn(u64) -> Option<u32>) -> bool {
        // the guest bytes the translation depends on: [pc - fetch_lo, pc + fetch_hi)
        let (lo, hi) = (std::cell::Cell::new(pc), std::cell::Cell::new(pc));
        let fetch = |a: u64| {
            lo.set(lo.get().min(a));
            hi.set(hi.get().max(a + 4));
            fetch(a)
        };
        let ok = self.translate_inner(pc, &fetch);
        self.fetch_lo = (pc - lo.get()) as u32;
        self.fetch_hi = (hi.get() - pc) as u32;
        ok
    }

    fn translate_inner(&mut self, pc: u64, fetch: &dyn Fn(u64) -> Option<u32>) -> bool {
        self.words.clear();
        self.insts.clear();
        while self.words.len() < MAX_BLOCK_INSNS {
            let Some(w) = fetch(pc + 4 * self.words.len() as u64) else {
                break;
            };
            let inst = decode(w);
            // An undefined instruction is reported when it is reached, so it starts its own
            // block.
            if inst == Inst::Undefined && !self.words.is_empty() {
                break;
            }
            self.words.push(w);
            self.insts.push(inst);
            // A conditional branch leaves through an exit stub when taken; the block goes on
            // with the not-taken path (fewer, longer blocks: fewer dispatches and links).
            if inst.ends_block() && !is_cond_exit(&inst) {
                break;
            }
        }
        if self.words.is_empty() {
            return false;
        }
        let n = self.insts.len();

        // Backward flag liveness, per flag. At a block exit the flags the target's code reads
        // before writing them are live (all of them where that is not known).
        self.need.clear();
        self.need.resize(n, 0);
        self.live_after.clear();
        self.live_after.resize(n, 0);
        // (only exits after a flag-setting instruction can make a difference)
        let first_writer = self.insts.iter().position(|i| i.writes_flags()).unwrap_or(n);
        let la = self.lookahead && first_writer < n;
        // (targets in the block's own pages only: reading other pages of a big program can
        // fault in pages that never run)
        let (lo, hi) = (pc & !0xfff, (pc + 4 * n as u64 + 0xfff) & !0xfff);
        let in_pages = |t: u64| t >= lo && t + 4 <= hi;
        let live_at = |t: u64| if la { flags_live_at(t, fetch, &in_pages) } else { F_ALL };
        let last = self.insts[n - 1];
        let mut live = if !last.ends_block() || is_cond_exit(&last) {
            live_at(pc + 4 * n as u64)
        } else {
            match last {
                Inst::B { off, .. } => live_at((pc + 4 * (n as u64 - 1)).wrapping_add(off as u64)),
                Inst::BCond { cond: Cond::Al | Cond::Nv, off } => live_at((pc + 4 * (n as u64 - 1)).wrapping_add(off as u64)),
                _ => F_ALL,
            }
        };
        for k in (0..n).rev() {
            let inst = self.insts[k];
            if is_cond_exit(&inst) {
                live |= if k > first_writer { live_at((pc + 4 * k as u64).wrapping_add(branch_off(&inst) as u64)) } else { F_ALL };
            }
            self.live_after[k] = live;
            if inst.writes_flags() {
                self.need[k] = live;
                live = 0;
            }
            live |= flag_reads(&inst);
        }

        let mut asm = std::mem::take(&mut self.asm);
        asm.clear();
        let mut sites = std::mem::take(&mut self.sites);
        sites.clear();
        let mut tr = Tr::new(asm, (pc & 0xfff) as i64, sites);
        self.map.clear();
        let mut ended = false;
        let mut k = 0;
        while k < n {
            tr.off = 4 * k as i64;
            tr.begin_unit();
            tr.need = self.need[k];
            tr.need_flags = self.need[k] != 0;
            self.map.push((tr.a.pos() as u32, k as u32));
            // a compare whose flags only feed a conditional branch: one RISC-V
            // compare-and-branch. An ALU instruction in between that cannot fault and does
            // not touch the flags or the compare's operands goes first.
            if k + 2 < n && self.live_after[k + 2] == 0 && matches!(self.insts[k + 2], Inst::BCond { .. }) {
                if let (Some(srcs), Some(d)) = (cmp_sources(&self.insts[k], &self.insts[k + 2]), simple_dest(&self.insts[k + 1])) {
                    if !srcs.contains(&d) {
                        self.map.pop();
                        self.map.push((tr.a.pos() as u32, k as u32 + 1));
                        tr.off = 4 * (k + 1) as i64;
                        tr.need = 0;
                        tr.need_flags = false;
                        tr.insn(self.words[k + 1], self.insts[k + 1]);
                        tr.end_unit();
                        tr.begin_unit();
                        // (fused takes the branch to be the instruction after the compare)
                        self.map.push((tr.a.pos() as u32, k as u32));
                        if let Some(done) = tr.fused(self.insts[k], self.insts[k + 2], &mut self.map, k + 1) {
                            tr.end_unit();
                            ended = done;
                            k += 3;
                            continue;
                        }
                        unreachable!("cmp_sources accepted it");
                    }
                }
            }
            if k + 1 < n && self.live_after[k + 1] == 0 {
                if let Some(done) = tr.fused(self.insts[k], self.insts[k + 1], &mut self.map, k) {
                    tr.end_unit();
                    ended = done;
                    k += 2;
                    continue;
                }
            }
            ended = tr.insn(self.words[k], self.insts[k]);
            tr.end_unit();
            k += 1;
        }
        if !ended {
            tr.off = 4 * n as i64;
            tr.begin_unit();
            tr.exit_to(0);
        }
        tr.a.finish();
        self.asm = tr.a;
        self.sites = tr.sites;
        self.n_insns = n as u32;
        true
    }
}

/// Translate the block starting at `pc`. `fetch(addr)` returns the instruction word at a
/// guest address, or None if it is not executable (the block then ends before it; a block
/// whose first instruction cannot be fetched is not translated: returns None).
pub fn translate_block(pc: u64, fetch: &dyn Fn(u64) -> Option<u32>) -> Option<Block> {
    let mut t = Translator::new();
    if !t.translate(pc, fetch) {
        return None;
    }
    Some(Block { code: t.code().to_vec(), n_insns: t.n_insns, map: t.map.clone() })
}
