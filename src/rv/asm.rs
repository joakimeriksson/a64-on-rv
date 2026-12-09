//! A small RV64 machine-code assembler: RV64I, M, A, Zba, Zbb and Zifencei, 32-bit encodings
//! only (no compressed instructions). Branch targets are labels resolved when the code is
//! finished, so all emitted code is position independent.

pub type Reg = u8;

pub const ZERO: Reg = 0;
pub const RA: Reg = 1;
pub const SP: Reg = 2;
pub const GP: Reg = 3;
pub const TP: Reg = 4;
pub const T0: Reg = 5;
pub const T1: Reg = 6;
pub const T2: Reg = 7;
pub const S0: Reg = 8;
pub const S1: Reg = 9;
pub const A0: Reg = 10;
pub const A1: Reg = 11;
pub const A2: Reg = 12;
pub const A3: Reg = 13;
pub const A4: Reg = 14;
pub const A5: Reg = 15;
pub const A6: Reg = 16;
pub const A7: Reg = 17;
pub const S2: Reg = 18;
pub const S3: Reg = 19;
pub const S4: Reg = 20;
pub const S5: Reg = 21;
pub const S6: Reg = 22;
pub const S7: Reg = 23;
pub const S8: Reg = 24;
pub const S9: Reg = 25;
pub const S10: Reg = 26;
pub const S11: Reg = 27;
pub const T3: Reg = 28;
pub const T4: Reg = 29;
pub const T5: Reg = 30;
pub const T6: Reg = 31;
// floating-point temporaries (ft0-ft3)
pub const F0: Reg = 0;
pub const F1: Reg = 1;
pub const F2: Reg = 2;
pub const F3: Reg = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(u32);

#[derive(Clone, Copy)]
enum FixKind {
    Branch,
    Jal,
}

pub struct Asm {
    pub code: Vec<u32>,
    labels: Vec<Option<u32>>,
    fixups: Vec<(usize, Label, FixKind)>,
    /// Position of the most recently bound label (see `retarget_last`).
    last_bind: usize,
    /// Number of labels bound so far (since `clear`).
    pub binds: u32,
    /// The integer registers the words emitted since it was last cleared write (see
    /// `writes_mask`).
    pub written: u32,
}

/// Per major opcode: 0 = writes no integer register (stores, branches, fences), 1 = writes
/// rd, 2 = JAL/JALR (with a link register: a call). Opcodes that write an FP rd count as
/// writing that integer register: an over-approximation.
const WCLASS: [u8; 32] = {
    let mut t = [1u8; 32];
    t[0x23 >> 2] = 0;
    t[0x27 >> 2] = 0;
    t[0x63 >> 2] = 0;
    t[0x0f >> 2] = 0;
    t[0x6f >> 2] = 2;
    t[0x67 >> 2] = 2;
    t
};

/// The integer registers an instruction word writes, as a mask (all of them for a call).
#[inline]
pub fn writes_mask(w: u32) -> u32 {
    let rd = (w >> 7) & 31;
    match WCLASS[((w >> 2) & 31) as usize] {
        0 => 0,
        1 => (1 << rd) & !1,
        _ => {
            if rd != 0 {
                !0
            } else {
                0
            }
        }
    }
}

pub fn fits_i12(v: i64) -> bool {
    (-2048..=2047).contains(&v)
}

fn r_type(f7: u32, rs2: Reg, rs1: Reg, f3: u32, rd: Reg, op: u32) -> u32 {
    (f7 << 25) | ((rs2 as u32) << 20) | ((rs1 as u32) << 15) | (f3 << 12) | ((rd as u32) << 7) | op
}

fn i_type(imm: i32, rs1: Reg, f3: u32, rd: Reg, op: u32) -> u32 {
    debug_assert!((-2048..=2047).contains(&imm), "imm12 out of range: {imm}");
    (((imm as u32) & 0xfff) << 20) | ((rs1 as u32) << 15) | (f3 << 12) | ((rd as u32) << 7) | op
}

fn s_type(imm: i32, rs2: Reg, rs1: Reg, f3: u32, op: u32) -> u32 {
    debug_assert!((-2048..=2047).contains(&imm), "imm12 out of range: {imm}");
    let i = imm as u32;
    (((i >> 5) & 0x7f) << 25) | ((rs2 as u32) << 20) | ((rs1 as u32) << 15) | (f3 << 12) | ((i & 0x1f) << 7) | op
}

fn b_type(off: i32, rs2: Reg, rs1: Reg, f3: u32) -> u32 {
    let i = off as u32;
    (((i >> 12) & 1) << 31)
        | (((i >> 5) & 0x3f) << 25)
        | ((rs2 as u32) << 20)
        | ((rs1 as u32) << 15)
        | (f3 << 12)
        | (((i >> 1) & 0xf) << 8)
        | (((i >> 11) & 1) << 7)
        | 0x63
}

fn j_type(off: i32, rd: Reg) -> u32 {
    let i = off as u32;
    (((i >> 20) & 1) << 31)
        | (((i >> 1) & 0x3ff) << 21)
        | (((i >> 11) & 1) << 20)
        | (((i >> 12) & 0xff) << 12)
        | ((rd as u32) << 7)
        | 0x6f
}

const OP: u32 = 0x33;
const OP_32: u32 = 0x3b;
const OP_IMM: u32 = 0x13;
const OP_IMM_32: u32 = 0x1b;
const LOAD: u32 = 0x03;
const STORE: u32 = 0x23;

impl Default for Asm {
    /// An empty assembler that has not allocated (cheap to `std::mem::take`).
    fn default() -> Self {
        Asm { code: Vec::new(), labels: Vec::new(), fixups: Vec::new(), last_bind: 0, binds: 0, written: 0 }
    }
}

impl Asm {
    pub fn new() -> Self {
        Asm { code: Vec::with_capacity(256), labels: Vec::new(), fixups: Vec::new(), last_bind: 0, binds: 0, written: 0 }
    }

    /// Start over, keeping the buffers.
    pub fn clear(&mut self) {
        self.last_bind = 0;
        self.binds = 0;
        self.code.clear();
        self.labels.clear();
        self.fixups.clear();
    }

    pub fn emit(&mut self, w: u32) {
        self.written |= writes_mask(w);
        self.code.push(w);
    }

    pub fn pos(&self) -> usize {
        self.code.len()
    }

    // ---- labels ----
    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }

    pub fn bind(&mut self, l: Label) {
        self.labels[l.0 as usize] = Some(self.code.len() as u32);
        self.last_bind = self.code.len();
        self.binds += 1;
    }

    /// Keep `retarget_last` from changing the instructions emitted so far.
    pub fn barrier(&mut self) {
        self.last_bind = self.code.len();
    }

    /// If the last instruction is an ALU operation, a load, LUI or AUIPC writing `from`, and
    /// no label points after it, make it write `to` instead (so a temporary that is only
    /// copied somewhere needs no copy). The caller guarantees `from` is not used later.
    pub fn retarget_last(&mut self, from: Reg, to: Reg) -> bool {
        let n = self.code.len();
        if n == 0 || n <= self.last_bind || from == 0 {
            return false;
        }
        let w = self.code[n - 1];
        if !matches!(w & 0x7f, 0x33 | 0x13 | 0x3b | 0x1b | 0x03 | 0x37 | 0x17) || (w >> 7) & 31 != from as u32 {
            return false;
        }
        self.code[n - 1] = (w & !(31 << 7)) | ((to as u32) << 7);
        self.written |= 1 << to;
        true
    }

    /// Resolve all label references. Panics on an unbound label or an out-of-range branch:
    /// both are translator bugs, not guest errors.
    pub fn finish(&mut self) {
        for &(at, l, kind) in &self.fixups {
            let target = self.labels[l.0 as usize].expect("unbound label");
            let off = (target as i64 - at as i64) * 4;
            let w = self.code[at];
            self.code[at] = match kind {
                FixKind::Branch => {
                    assert!((-4096..4096).contains(&off), "branch out of range");
                    w | b_type(off as i32, 0, 0, 0) & !0x7f
                }
                FixKind::Jal => {
                    assert!((-(1 << 20)..(1 << 20)).contains(&off), "jal out of range");
                    w | j_type(off as i32, 0) & !0x7f
                }
            };
        }
        self.fixups.clear();
    }

    fn branch(&mut self, f3: u32, rs1: Reg, rs2: Reg, l: Label) {
        self.fixups.push((self.code.len(), l, FixKind::Branch));
        // Offset bits are filled in by finish(); keep only the register and funct3 fields.
        let w = b_type(0, rs2, rs1, f3);
        self.emit(w);
    }

    pub fn beq(&mut self, a: Reg, b: Reg, l: Label) {
        self.branch(0, a, b, l)
    }
    pub fn bne(&mut self, a: Reg, b: Reg, l: Label) {
        self.branch(1, a, b, l)
    }
    pub fn blt(&mut self, a: Reg, b: Reg, l: Label) {
        self.branch(4, a, b, l)
    }
    pub fn bge(&mut self, a: Reg, b: Reg, l: Label) {
        self.branch(5, a, b, l)
    }
    pub fn bltu(&mut self, a: Reg, b: Reg, l: Label) {
        self.branch(6, a, b, l)
    }
    pub fn bgeu(&mut self, a: Reg, b: Reg, l: Label) {
        self.branch(7, a, b, l)
    }
    pub fn beqz(&mut self, a: Reg, l: Label) {
        self.beq(a, ZERO, l)
    }
    pub fn bnez(&mut self, a: Reg, l: Label) {
        self.bne(a, ZERO, l)
    }
    pub fn j(&mut self, l: Label) {
        self.fixups.push((self.code.len(), l, FixKind::Jal));
        self.emit(j_type(0, ZERO));
    }

    // ---- upper immediates, jumps ----
    pub fn lui(&mut self, rd: Reg, imm20: u32) {
        self.emit(((imm20 & 0xfffff) << 12) | ((rd as u32) << 7) | 0x37)
    }
    pub fn auipc(&mut self, rd: Reg, imm20: u32) {
        self.emit(((imm20 & 0xfffff) << 12) | ((rd as u32) << 7) | 0x17)
    }
    pub fn jalr(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 0, rd, 0x67))
    }
    pub fn ret(&mut self) {
        self.jalr(ZERO, RA, 0)
    }

    // ---- loads / stores ----
    pub fn lb(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 0, rd, LOAD))
    }
    pub fn lh(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 1, rd, LOAD))
    }
    pub fn lw(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 2, rd, LOAD))
    }
    pub fn ld(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 3, rd, LOAD))
    }
    pub fn lbu(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 4, rd, LOAD))
    }
    pub fn lhu(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 5, rd, LOAD))
    }
    pub fn lwu(&mut self, rd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 6, rd, LOAD))
    }
    pub fn sb(&mut self, rs2: Reg, rs1: Reg, off: i32) {
        self.emit(s_type(off, rs2, rs1, 0, STORE))
    }
    pub fn sh(&mut self, rs2: Reg, rs1: Reg, off: i32) {
        self.emit(s_type(off, rs2, rs1, 1, STORE))
    }
    pub fn sw(&mut self, rs2: Reg, rs1: Reg, off: i32) {
        self.emit(s_type(off, rs2, rs1, 2, STORE))
    }
    pub fn sd(&mut self, rs2: Reg, rs1: Reg, off: i32) {
        self.emit(s_type(off, rs2, rs1, 3, STORE))
    }
    /// Load of `1 << size` bytes, zero- or sign-extended to 64 bits.
    pub fn load(&mut self, size: u32, signed: bool, rd: Reg, rs1: Reg, off: i32) {
        match (size, signed) {
            (0, false) => self.lbu(rd, rs1, off),
            (0, true) => self.lb(rd, rs1, off),
            (1, false) => self.lhu(rd, rs1, off),
            (1, true) => self.lh(rd, rs1, off),
            (2, false) => self.lwu(rd, rs1, off),
            (2, true) => self.lw(rd, rs1, off),
            (3, _) => self.ld(rd, rs1, off),
            _ => unreachable!(),
        }
    }
    pub fn store(&mut self, size: u32, rs2: Reg, rs1: Reg, off: i32) {
        match size {
            0 => self.sb(rs2, rs1, off),
            1 => self.sh(rs2, rs1, off),
            2 => self.sw(rs2, rs1, off),
            3 => self.sd(rs2, rs1, off),
            _ => unreachable!(),
        }
    }

    // ---- immediate ALU ----
    pub fn addi(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 0, rd, OP_IMM))
    }
    pub fn slti(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 2, rd, OP_IMM))
    }
    pub fn sltiu(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 3, rd, OP_IMM))
    }
    pub fn xori(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 4, rd, OP_IMM))
    }
    pub fn ori(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 6, rd, OP_IMM))
    }
    pub fn andi(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 7, rd, OP_IMM))
    }
    pub fn slli(&mut self, rd: Reg, rs1: Reg, sh: u32) {
        assert!(sh < 64);
        self.emit(i_type(sh as i32, rs1, 1, rd, OP_IMM))
    }
    pub fn srli(&mut self, rd: Reg, rs1: Reg, sh: u32) {
        assert!(sh < 64);
        self.emit(i_type(sh as i32, rs1, 5, rd, OP_IMM))
    }
    pub fn srai(&mut self, rd: Reg, rs1: Reg, sh: u32) {
        assert!(sh < 64);
        self.emit(i_type((0x400 | sh) as i32, rs1, 5, rd, OP_IMM))
    }
    pub fn addiw(&mut self, rd: Reg, rs1: Reg, imm: i32) {
        self.emit(i_type(imm, rs1, 0, rd, OP_IMM_32))
    }
    pub fn slliw(&mut self, rd: Reg, rs1: Reg, sh: u32) {
        assert!(sh < 32);
        self.emit(i_type(sh as i32, rs1, 1, rd, OP_IMM_32))
    }
    pub fn srliw(&mut self, rd: Reg, rs1: Reg, sh: u32) {
        assert!(sh < 32);
        self.emit(i_type(sh as i32, rs1, 5, rd, OP_IMM_32))
    }
    pub fn sraiw(&mut self, rd: Reg, rs1: Reg, sh: u32) {
        assert!(sh < 32);
        self.emit(i_type((0x400 | sh) as i32, rs1, 5, rd, OP_IMM_32))
    }

    // ---- register ALU ----
    pub fn add(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 0, rd, OP))
    }
    pub fn sub(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 0, rd, OP))
    }
    pub fn sll(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 1, rd, OP))
    }
    pub fn slt(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 2, rd, OP))
    }
    pub fn sltu(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 3, rd, OP))
    }
    pub fn xor(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 4, rd, OP))
    }
    pub fn srl(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 5, rd, OP))
    }
    pub fn sra(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 5, rd, OP))
    }
    pub fn or(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 6, rd, OP))
    }
    pub fn and(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 7, rd, OP))
    }
    pub fn addw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 0, rd, OP_32))
    }
    pub fn subw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 0, rd, OP_32))
    }
    pub fn sllw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 1, rd, OP_32))
    }
    pub fn srlw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0, b, a, 5, rd, OP_32))
    }
    pub fn sraw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 5, rd, OP_32))
    }

    // ---- M ----
    pub fn mul(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 0, rd, OP))
    }
    pub fn mulh(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 1, rd, OP))
    }
    pub fn mulhu(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 3, rd, OP))
    }
    pub fn div(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 4, rd, OP))
    }
    pub fn divu(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 5, rd, OP))
    }
    pub fn rem(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 6, rd, OP))
    }
    pub fn remu(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 7, rd, OP))
    }
    pub fn mulw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 0, rd, OP_32))
    }
    pub fn divw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 4, rd, OP_32))
    }
    pub fn divuw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(1, b, a, 5, rd, OP_32))
    }

    // ---- Zba ----
    /// add.uw rd, a, b: rd = zext32(a) + b
    pub fn add_uw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x04, b, a, 0, rd, OP_32))
    }
    pub fn sh1add(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x10, b, a, 2, rd, OP))
    }
    pub fn sh2add(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x10, b, a, 4, rd, OP))
    }
    pub fn sh3add(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x10, b, a, 6, rd, OP))
    }
    /// slli.uw rd, a, sh: rd = zext32(a) << sh
    pub fn slli_uw(&mut self, rd: Reg, a: Reg, sh: u32) {
        assert!(sh < 64);
        self.emit(i_type((0x080 | sh) as i32, a, 1, rd, OP_IMM_32))
    }
    pub fn zext_w(&mut self, rd: Reg, a: Reg) {
        self.add_uw(rd, a, ZERO)
    }

    // ---- Zbb ----
    pub fn andn(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 7, rd, OP))
    }
    pub fn orn(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 6, rd, OP))
    }
    pub fn xnor(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x20, b, a, 4, rd, OP))
    }
    pub fn clz(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x600, a, 1, rd, OP_IMM))
    }
    pub fn ctz(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x601, a, 1, rd, OP_IMM))
    }
    pub fn cpop(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x602, a, 1, rd, OP_IMM))
    }
    pub fn clzw(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x600, a, 1, rd, OP_IMM_32))
    }
    pub fn ctzw(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x601, a, 1, rd, OP_IMM_32))
    }
    pub fn sext_b(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x604, a, 1, rd, OP_IMM))
    }
    pub fn sext_h(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x605, a, 1, rd, OP_IMM))
    }
    pub fn sext_w(&mut self, rd: Reg, a: Reg) {
        self.addiw(rd, a, 0)
    }
    pub fn zext_h(&mut self, rd: Reg, a: Reg) {
        // zext.h (RV64) = 0000100 00000 rs1 100 rd 0111011
        self.emit(r_type(0x04, 0, a, 4, rd, OP_32))
    }
    pub fn rol(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x30, b, a, 1, rd, OP))
    }
    pub fn ror(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x30, b, a, 5, rd, OP))
    }
    pub fn rorw(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x30, b, a, 5, rd, OP_32))
    }
    pub fn rori(&mut self, rd: Reg, a: Reg, sh: u32) {
        assert!(sh < 64);
        self.emit(i_type((0x600 | sh) as i32, a, 5, rd, OP_IMM))
    }
    pub fn roriw(&mut self, rd: Reg, a: Reg, sh: u32) {
        assert!(sh < 32);
        self.emit(i_type((0x600 | sh) as i32, a, 5, rd, OP_IMM_32))
    }
    pub fn rev8(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x6b8, a, 5, rd, OP_IMM))
    }
    pub fn orc_b(&mut self, rd: Reg, a: Reg) {
        self.emit(i_type(0x287, a, 5, rd, OP_IMM))
    }
    pub fn max(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x05, b, a, 6, rd, OP))
    }
    pub fn maxu(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x05, b, a, 7, rd, OP))
    }
    pub fn min(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x05, b, a, 4, rd, OP))
    }
    pub fn minu(&mut self, rd: Reg, a: Reg, b: Reg) {
        self.emit(r_type(0x05, b, a, 5, rd, OP))
    }

    // ---- fences, system ----
    /// fence pred, succ with 4-bit IORW sets.
    pub fn fence(&mut self, pred: u32, succ: u32) {
        self.emit((pred << 24) | (succ << 20) | 0x0f)
    }
    pub fn fence_rw_rw(&mut self) {
        self.fence(0b0011, 0b0011)
    }
    pub fn fence_i(&mut self) {
        self.emit(0x0000_100f)
    }
    pub fn ecall(&mut self) {
        self.emit(0x0000_0073)
    }
    pub fn ebreak(&mut self) {
        self.emit(0x0010_0073)
    }
    /// rdtime rd (csrrs rd, time, x0)
    pub fn rdtime(&mut self, rd: Reg) {
        self.emit((0xc01 << 20) | (2 << 12) | ((rd as u32) << 7) | 0x73)
    }

    // ---- A (LR/SC, AMO) ----
    fn amo(&mut self, f5: u32, aq: bool, rl: bool, rs2: Reg, rs1: Reg, w: u32, rd: Reg) {
        let f7 = (f5 << 2) | ((aq as u32) << 1) | (rl as u32);
        self.emit(r_type(f7, rs2, rs1, w, rd, 0x2f))
    }
    /// lr.w / lr.d (`dword` selects .d)
    pub fn lr(&mut self, dword: bool, rd: Reg, addr: Reg, aq: bool, rl: bool) {
        self.amo(0x02, aq, rl, ZERO, addr, if dword { 3 } else { 2 }, rd)
    }
    pub fn sc(&mut self, dword: bool, rd: Reg, val: Reg, addr: Reg, aq: bool, rl: bool) {
        self.amo(0x03, aq, rl, val, addr, if dword { 3 } else { 2 }, rd)
    }

    // ---- F / D ----
    // `d` selects double precision (fmt = 1) over single (fmt = 0). `rm` is the rounding
    // mode field: RNE 0, RTZ 1, RDN 2, RUP 3, RMM 4, dynamic 7.
    pub fn flw(&mut self, fd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 2, fd, 0x07))
    }
    pub fn fld(&mut self, fd: Reg, rs1: Reg, off: i32) {
        self.emit(i_type(off, rs1, 3, fd, 0x07))
    }
    pub fn fsw(&mut self, fs: Reg, rs1: Reg, off: i32) {
        self.emit(s_type(off, fs, rs1, 2, 0x27))
    }
    pub fn fsd(&mut self, fs: Reg, rs1: Reg, off: i32) {
        self.emit(s_type(off, fs, rs1, 3, 0x27))
    }
    /// fl{w,d} by precision
    pub fn fload(&mut self, d: bool, fd: Reg, rs1: Reg, off: i32) {
        if d {
            self.fld(fd, rs1, off)
        } else {
            self.flw(fd, rs1, off)
        }
    }
    pub fn fstore(&mut self, d: bool, fs: Reg, rs1: Reg, off: i32) {
        if d {
            self.fsd(fs, rs1, off)
        } else {
            self.fsw(fs, rs1, off)
        }
    }
    fn fop(&mut self, f5: u32, d: bool, rs2: Reg, rs1: Reg, rm: u32, rd: Reg) {
        self.emit(r_type((f5 << 2) | d as u32, rs2, rs1, rm, rd, 0x53))
    }
    pub fn fadd(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x00, d, b, a, 7, rd)
    }
    pub fn fsub(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x01, d, b, a, 7, rd)
    }
    pub fn fmul(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x02, d, b, a, 7, rd)
    }
    pub fn fdiv(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x03, d, b, a, 7, rd)
    }
    pub fn fsqrt(&mut self, d: bool, rd: Reg, a: Reg) {
        self.fop(0x0b, d, 0, a, 7, rd)
    }
    pub fn fsgnjn(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x04, d, b, a, 1, rd)
    }
    /// fcvt.s.d (to_double = false) / fcvt.d.s
    pub fn fcvt_fp(&mut self, to_double: bool, rd: Reg, a: Reg) {
        if to_double {
            self.fop(0x08, true, 0, a, 7, rd)
        } else {
            self.fop(0x08, false, 1, a, 7, rd)
        }
    }
    pub fn feq(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x14, d, b, a, 2, rd)
    }
    pub fn flt(&mut self, d: bool, rd: Reg, a: Reg, b: Reg) {
        self.fop(0x14, d, b, a, 1, rd)
    }
    /// float -> integer: `l` = 64-bit result, `u` = unsigned.
    pub fn fcvt_to_int(&mut self, d: bool, l: bool, u: bool, rd: Reg, a: Reg, rm: u32) {
        self.fop(0x18, d, ((l as u8) << 1) | u as u8, a, rm, rd)
    }
    /// integer -> float: `l` = 64-bit source, `u` = unsigned.
    pub fn fcvt_from_int(&mut self, d: bool, l: bool, u: bool, rd: Reg, a: Reg) {
        self.fop(0x1a, d, ((l as u8) << 1) | u as u8, a, 7, rd)
    }
    pub fn fmv_x(&mut self, d: bool, rd: Reg, a: Reg) {
        self.fop(0x1c, d, 0, a, 0, rd)
    }
    pub fn fmv_f(&mut self, d: bool, rd: Reg, a: Reg) {
        self.fop(0x1e, d, 0, a, 0, rd)
    }
    /// R4-type fused multiply-add: op = 0x43 fmadd, 0x47 fmsub, 0x4b fnmsub, 0x4f fnmadd,
    /// with the RISC-V meanings (fmadd: rs1*rs2 + rs3, fmsub: rs1*rs2 - rs3,
    /// fnmsub: -(rs1*rs2) + rs3, fnmadd: -(rs1*rs2) - rs3).
    pub fn fma(&mut self, op: u32, d: bool, rd: Reg, rs1: Reg, rs2: Reg, rs3: Reg) {
        self.emit(((rs3 as u32) << 27) | ((d as u32) << 25) | ((rs2 as u32) << 20) | ((rs1 as u32) << 15) | (7 << 12) | ((rd as u32) << 7) | op)
    }
    /// csrrw rd, csr, rs1
    pub fn csrrw(&mut self, rd: Reg, csr: u32, rs1: Reg) {
        self.emit((csr << 20) | ((rs1 as u32) << 15) | (1 << 12) | ((rd as u32) << 7) | 0x73)
    }
    /// csrrs rd, csr, rs1 (csrr when rs1 = zero)
    pub fn csrrs(&mut self, rd: Reg, csr: u32, rs1: Reg) {
        self.emit((csr << 20) | ((rs1 as u32) << 15) | (2 << 12) | ((rd as u32) << 7) | 0x73)
    }

    // ---- pseudo instructions ----
    pub fn mv(&mut self, rd: Reg, a: Reg) {
        if rd != a {
            self.addi(rd, a, 0)
        }
    }
    pub fn neg(&mut self, rd: Reg, a: Reg) {
        self.sub(rd, ZERO, a)
    }
    pub fn not(&mut self, rd: Reg, a: Reg) {
        self.xori(rd, a, -1)
    }
    pub fn seqz(&mut self, rd: Reg, a: Reg) {
        self.sltiu(rd, a, 1)
    }
    pub fn snez(&mut self, rd: Reg, a: Reg) {
        self.sltu(rd, ZERO, a)
    }

    /// Load a 64-bit constant (the usual lui/addiw/slli/addi recursion).
    pub fn li(&mut self, rd: Reg, val: i64) {
        if fits_i12(val) {
            self.addi(rd, ZERO, val as i32);
            return;
        }
        if val == val as i32 as i64 {
            let lo = ((val << 52) >> 52) as i32;
            let hi = ((val - lo as i64) >> 12) as u32 & 0xfffff;
            self.lui(rd, hi);
            if lo != 0 {
                self.addiw(rd, rd, lo);
            }
            return;
        }
        // Constants that are a 32-bit-or-smaller value shifted left: li + slli.
        let tz = val.trailing_zeros();
        if tz >= 12 {
            let s = val >> tz;
            if s == s as i32 as i64 {
                self.li(rd, s);
                self.slli(rd, rd, tz);
                return;
            }
        }
        // Zero-extended 32-bit values (e.g. 0x8000_0000..0xffff_ffff): li sign-extended + zext.
        if val >> 32 == 0 {
            self.li(rd, val as i32 as i64);
            self.zext_w(rd, rd);
            return;
        }
        let lo = ((val << 52) >> 52) as i32;
        let hi = (val.wrapping_sub(lo as i64)) >> 12;
        let sh = hi.trailing_zeros().min(63 - 12);
        let hi_s = hi >> sh;
        self.li(rd, hi_s);
        self.slli(rd, rd, 12 + sh);
        if lo != 0 {
            self.addi(rd, rd, lo);
        }
    }

    /// rd = rs + imm, using `tmp` when the immediate does not fit in 12 bits.
    pub fn addi_big(&mut self, rd: Reg, rs: Reg, imm: i64, tmp: Reg) {
        if fits_i12(imm) {
            if imm != 0 || rd != rs {
                self.addi(rd, rs, imm as i32);
            }
        } else {
            self.li(tmp, imm);
            self.add(rd, rs, tmp);
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.code.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}
