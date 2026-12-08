//! A minimal RV64 interpreter used to run translated code on hosts that are not RISC-V
//! (unit and differential tests on a development machine). It covers exactly the
//! instructions the translator emits: RV64IM, Zba, Zbb, LR/SC and fences. Memory accesses go
//! straight to host memory (guest address = host address), like the translated code does on
//! the real target.
//!
//! The decoder here is written from the specification independently of `asm.rs`, so the two
//! check each other.

/// A host function the simulated code may call (by jumping to `addr`): receives a0..a7,
/// returns a0.
pub type HostCall = Box<dyn Fn(&[u64; 8]) -> u64>;

pub struct Sim {
    pub x: [u64; 32],
    pub f: [u64; 32],
    pub fcsr: u32,
    pub pc: u64,
    pub steps: u64,
    reservation: Option<u64>,
    pub hostcalls: Vec<(u64, HostCall)>,
}

#[derive(Debug)]
pub enum SimError {
    Illegal { pc: u64, insn: u32 },
    StepLimit,
}

fn sext(v: u64, bits: u32) -> u64 {
    let s = 64 - bits;
    (((v << s) as i64) >> s) as u64
}

impl Default for Sim {
    fn default() -> Self {
        Self::new()
    }
}

impl Sim {
    pub fn new() -> Self {
        Sim { x: [0; 32], f: [0; 32], fcsr: 0, pc: 0, steps: 0, reservation: None, hostcalls: Vec::new() }
    }

    fn w(&mut self, rd: usize, v: u64) {
        if rd != 0 {
            self.x[rd] = v;
        }
    }

    /// Call the function at `entry` with the RISC-V calling convention: a0..a7 = `args`,
    /// returns a0 when it returns to the (fake) return address.
    ///
    /// # Safety
    /// `entry` must point at RV64 code, and every memory access that code makes must be valid.
    pub unsafe fn call(&mut self, entry: u64, args: &[u64], limit: u64) -> Result<u64, SimError> {
        const MAGIC_RA: u64 = 0xdead_0000_0000_0000;
        for (i, &a) in args.iter().enumerate() {
            self.x[10 + i] = a;
        }
        self.x[1] = MAGIC_RA;
        self.pc = entry;
        let start = self.steps;
        while self.pc != MAGIC_RA {
            if self.steps - start >= limit {
                return Err(SimError::StepLimit);
            }
            if let Some((_, f)) = self.hostcalls.iter().find(|(a, _)| *a == self.pc) {
                let args: [u64; 8] = self.x[10..18].try_into().unwrap();
                self.x[10] = f(&args);
                // a host function may change every caller-saved register
                for r in [5, 6, 7, 11, 12, 13, 14, 15, 16, 17, 28, 29, 30, 31] {
                    self.x[r] = 0x5a5a_5a5a_0000_0000 ^ (r as u64 * 0x1111);
                }
                self.pc = self.x[1];
                continue;
            }
            self.step()?;
        }
        Ok(self.x[10])
    }

    /// # Safety
    /// See [`Sim::call`].
    pub unsafe fn step(&mut self) -> Result<(), SimError> {
        let pc = self.pc;
        let i = (pc as *const u32).read_unaligned();
        self.steps += 1;
        let ill = || SimError::Illegal { pc, insn: i };
        if i & 3 != 3 {
            return Err(ill());
        }
        let op = i & 0x7f;
        let rd = ((i >> 7) & 31) as usize;
        let f3 = (i >> 12) & 7;
        let rs1 = ((i >> 15) & 31) as usize;
        let rs2 = ((i >> 20) & 31) as usize;
        let f7 = i >> 25;
        let a = self.x[rs1];
        let b = self.x[rs2];
        let imm_i = sext((i >> 20) as u64, 12);
        let imm_s = sext((((i >> 25) << 5) | ((i >> 7) & 31)) as u64, 12);
        let mut next = pc.wrapping_add(4);
        match op {
            0x37 => self.w(rd, sext((i & 0xffff_f000) as u64, 32)),
            0x17 => self.w(rd, pc.wrapping_add(sext((i & 0xffff_f000) as u64, 32))),
            0x6f => {
                let off = (((i >> 31) & 1) << 20) | (((i >> 21) & 0x3ff) << 1) | (((i >> 20) & 1) << 11) | (((i >> 12) & 0xff) << 12);
                self.w(rd, next);
                next = pc.wrapping_add(sext(off as u64, 21));
            }
            0x67 => {
                if f3 != 0 {
                    return Err(ill());
                }
                let t = a.wrapping_add(imm_i) & !1;
                self.w(rd, next);
                next = t;
            }
            0x63 => {
                let off = (((i >> 31) & 1) << 12) | (((i >> 7) & 1) << 11) | (((i >> 25) & 0x3f) << 5) | (((i >> 8) & 0xf) << 1);
                let taken = match f3 {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i64) < (b as i64),
                    5 => (a as i64) >= (b as i64),
                    6 => a < b,
                    7 => a >= b,
                    _ => return Err(ill()),
                };
                if taken {
                    next = pc.wrapping_add(sext(off as u64, 13));
                }
            }
            0x03 => {
                let addr = a.wrapping_add(imm_i);
                let v = match f3 {
                    0 => sext((addr as *const u8).read() as u64, 8),
                    1 => sext((addr as *const u16).read_unaligned() as u64, 16),
                    2 => sext((addr as *const u32).read_unaligned() as u64, 32),
                    3 => (addr as *const u64).read_unaligned(),
                    4 => (addr as *const u8).read() as u64,
                    5 => (addr as *const u16).read_unaligned() as u64,
                    6 => (addr as *const u32).read_unaligned() as u64,
                    _ => return Err(ill()),
                };
                self.w(rd, v);
            }
            0x23 => {
                let addr = a.wrapping_add(imm_s);
                match f3 {
                    0 => (addr as *mut u8).write(b as u8),
                    1 => (addr as *mut u16).write_unaligned(b as u16),
                    2 => (addr as *mut u32).write_unaligned(b as u32),
                    3 => (addr as *mut u64).write_unaligned(b),
                    _ => return Err(ill()),
                }
                self.reservation = None;
            }
            0x13 => {
                let sh = ((i >> 20) & 63) as u32;
                let hi6 = i >> 26;
                let v = match f3 {
                    0 => a.wrapping_add(imm_i),
                    2 => ((a as i64) < (imm_i as i64)) as u64,
                    3 => (a < imm_i) as u64,
                    4 => a ^ imm_i,
                    6 => a | imm_i,
                    7 => a & imm_i,
                    1 => match hi6 {
                        0x00 => a << sh,
                        0x18 => match (i >> 20) & 0x3f {
                            // Zbb unary ops (funct12 = 0x600..)
                            0 => a.leading_zeros() as u64,
                            1 => a.trailing_zeros() as u64,
                            2 => a.count_ones() as u64,
                            4 => sext(a & 0xff, 8),
                            5 => sext(a & 0xffff, 16),
                            _ => return Err(ill()),
                        },
                        _ => return Err(ill()),
                    },
                    5 => match hi6 {
                        0x00 => a >> sh,
                        0x10 => ((a as i64) >> sh) as u64,
                        0x18 => a.rotate_right(sh),
                        0x1a if (i >> 20) & 0xfff == 0x6b8 => a.swap_bytes(),
                        0x0a if (i >> 20) & 0xfff == 0x287 => {
                            let mut r = 0u64;
                            for k in 0..8 {
                                if (a >> (8 * k)) & 0xff != 0 {
                                    r |= 0xff << (8 * k);
                                }
                            }
                            r
                        }
                        _ => return Err(ill()),
                    },
                    _ => return Err(ill()),
                };
                self.w(rd, v);
            }
            0x1b => {
                let sh = ((i >> 20) & 31) as u32;
                let f7i = i >> 25;
                let v = match f3 {
                    0 => sext(a.wrapping_add(imm_i) & 0xffff_ffff, 32),
                    1 if f7i == 0 => sext(((a as u32) << sh) as u64, 32),
                    1 if (i >> 26) == 0x02 => (a & 0xffff_ffff) << ((i >> 20) & 63),
                    1 if f7i == 0x30 => match (i >> 20) & 31 {
                        0 => (a as u32).leading_zeros() as u64,
                        1 => (a as u32).trailing_zeros() as u64,
                        2 => (a as u32).count_ones() as u64,
                        _ => return Err(ill()),
                    },
                    5 if f7i == 0 => sext(((a as u32) >> sh) as u64, 32),
                    5 if f7i == 0x20 => sext(((a as i32) >> sh) as u32 as u64, 32),
                    5 if f7i == 0x30 => sext((a as u32).rotate_right(sh) as u64, 32),
                    _ => return Err(ill()),
                };
                self.w(rd, v);
            }
            0x33 => {
                let sh = (b & 63) as u32;
                let v = match (f7, f3) {
                    (0, 0) => a.wrapping_add(b),
                    (0x20, 0) => a.wrapping_sub(b),
                    (0, 1) => a << sh,
                    (0, 2) => ((a as i64) < (b as i64)) as u64,
                    (0, 3) => (a < b) as u64,
                    (0, 4) => a ^ b,
                    (0, 5) => a >> sh,
                    (0x20, 5) => ((a as i64) >> sh) as u64,
                    (0, 6) => a | b,
                    (0, 7) => a & b,
                    (1, 0) => a.wrapping_mul(b),
                    (1, 1) => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
                    (1, 2) => (((a as i64 as i128) * (b as u128 as i128)) >> 64) as u64,
                    (1, 3) => (((a as u128) * (b as u128)) >> 64) as u64,
                    (1, 4) => {
                        if b == 0 {
                            u64::MAX
                        } else {
                            (a as i64).wrapping_div(b as i64) as u64
                        }
                    }
                    (1, 5) => {
                        if b == 0 {
                            u64::MAX
                        } else {
                            a / b
                        }
                    }
                    (1, 6) => {
                        if b == 0 {
                            a
                        } else {
                            (a as i64).wrapping_rem(b as i64) as u64
                        }
                    }
                    (1, 7) => {
                        if b == 0 {
                            a
                        } else {
                            a % b
                        }
                    }
                    (0x10, 2) => (a << 1).wrapping_add(b),
                    (0x10, 4) => (a << 2).wrapping_add(b),
                    (0x10, 6) => (a << 3).wrapping_add(b),
                    (0x20, 7) => a & !b,
                    (0x20, 6) => a | !b,
                    (0x20, 4) => !(a ^ b),
                    (0x30, 1) => a.rotate_left(sh),
                    (0x30, 5) => a.rotate_right(sh),
                    (0x05, 6) => (a as i64).max(b as i64) as u64,
                    (0x05, 7) => a.max(b),
                    (0x05, 4) => (a as i64).min(b as i64) as u64,
                    (0x05, 5) => a.min(b),
                    _ => return Err(ill()),
                };
                self.w(rd, v);
            }
            0x3b => {
                let sh = (b & 31) as u32;
                let (a32, b32) = (a as u32, b as u32);
                let v = match (f7, f3) {
                    (0, 0) => sext(a32.wrapping_add(b32) as u64, 32),
                    (0x20, 0) => sext(a32.wrapping_sub(b32) as u64, 32),
                    (0, 1) => sext((a32 << sh) as u64, 32),
                    (0, 5) => sext((a32 >> sh) as u64, 32),
                    (0x20, 5) => sext(((a32 as i32) >> sh) as u32 as u64, 32),
                    (1, 0) => sext(a32.wrapping_mul(b32) as u64, 32),
                    (1, 4) => {
                        let r = if b32 == 0 { u32::MAX } else { (a32 as i32).wrapping_div(b32 as i32) as u32 };
                        sext(r as u64, 32)
                    }
                    (1, 5) => sext(if b32 == 0 { u32::MAX } else { a32 / b32 } as u64, 32),
                    (1, 6) => sext(if b32 == 0 { a32 } else { (a32 as i32).wrapping_rem(b32 as i32) as u32 } as u64, 32),
                    (1, 7) => sext(if b32 == 0 { a32 } else { a32 % b32 } as u64, 32),
                    (0x04, 0) => (a & 0xffff_ffff).wrapping_add(b),
                    (0x04, 4) if rs2 == 0 => a & 0xffff,
                    (0x30, 5) => sext(a32.rotate_right(sh) as u64, 32),
                    (0x30, 1) => sext(a32.rotate_left(sh) as u64, 32),
                    _ => return Err(ill()),
                };
                self.w(rd, v);
            }
            0x2f => {
                let f5 = i >> 27;
                let dword = match f3 {
                    2 => false,
                    3 => true,
                    _ => return Err(ill()),
                };
                match f5 {
                    0x02 => {
                        let v = if dword { (a as *const u64).read() } else { sext((a as *const u32).read() as u64, 32) };
                        self.reservation = Some(a);
                        self.w(rd, v);
                    }
                    0x03 => {
                        if self.reservation == Some(a) {
                            if dword {
                                (a as *mut u64).write(b)
                            } else {
                                (a as *mut u32).write(b as u32)
                            }
                            self.w(rd, 0);
                        } else {
                            self.w(rd, 1);
                        }
                        self.reservation = None;
                    }
                    _ => return Err(ill()),
                }
            }
            0x0f => {} // fence, fence.i
            0x73 => {
                let csr = i >> 20;
                let old = match csr {
                    0xc01 => self.steps,
                    1 => (self.fcsr & 0x1f) as u64,
                    2 => ((self.fcsr >> 5) & 7) as u64,
                    3 => self.fcsr as u64,
                    _ => return Err(ill()),
                };
                let newv = match f3 {
                    1 => Some(a),
                    2 => if rs1 != 0 { Some(old | a) } else { None },
                    _ => return Err(ill()),
                };
                if let Some(v) = newv {
                    match csr {
                        1 => self.fcsr = (self.fcsr & !0x1f) | (v as u32 & 0x1f),
                        2 => self.fcsr = (self.fcsr & 0x1f) | ((v as u32 & 7) << 5),
                        3 => self.fcsr = v as u32 & 0xff,
                        _ => return Err(ill()),
                    }
                }
                self.w(rd, old);
            }
            0x07 => {
                let addr = a.wrapping_add(imm_i);
                self.f[rd] = match f3 {
                    2 => 0xffff_ffff_0000_0000 | (addr as *const u32).read_unaligned() as u64,
                    3 => (addr as *const u64).read_unaligned(),
                    _ => return Err(ill()),
                };
            }
            0x27 => {
                let addr = a.wrapping_add(imm_s);
                match f3 {
                    2 => (addr as *mut u32).write_unaligned(self.f[rs2] as u32),
                    3 => (addr as *mut u64).write_unaligned(self.f[rs2]),
                    _ => return Err(ill()),
                }
            }
            0x53 => self.op_fp(i, rd, rs1, rs2, f3).ok_or_else(ill)?,
            0x43 | 0x47 | 0x4b | 0x4f => {
                let d = (i >> 25) & 3 == 1;
                let rs3 = (i >> 27) as usize;
                let (x, y, z) = (self.f[rs1], self.f[rs2], self.f[(rs3) & 31]);
                let r = if d {
                    let (x, y, z) = (f64::from_bits(x), f64::from_bits(y), f64::from_bits(z));
                    let v = match op {
                        0x43 => x.mul_add(y, z),
                        0x47 => x.mul_add(y, -z),
                        0x4b => (-x).mul_add(y, z),
                        _ => (-x).mul_add(y, -z),
                    };
                    canon_d(v)
                } else {
                    let (x, y, z) = (f32::from_bits(x as u32), f32::from_bits(y as u32), f32::from_bits(z as u32));
                    let v = match op {
                        0x43 => x.mul_add(y, z),
                        0x47 => x.mul_add(y, -z),
                        0x4b => (-x).mul_add(y, z),
                        _ => (-x).mul_add(y, -z),
                    };
                    canon_s(v)
                };
                self.f[rd] = r;
            }
            _ => return Err(ill()),
        }
        self.pc = next;
        Ok(())
    }
}

/// RISC-V results: any NaN becomes the canonical NaN; singles are NaN-boxed.
fn canon_d(v: f64) -> u64 {
    if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        v.to_bits()
    }
}
fn canon_s(v: f32) -> u64 {
    0xffff_ffff_0000_0000 | if v.is_nan() { 0x7fc0_0000 } else { v.to_bits() as u64 }
}

fn round_mode(x: f64, rm: u32) -> f64 {
    match rm {
        1 => x.trunc(),
        2 => x.floor(),
        3 => x.ceil(),
        4 => x.round(),
        _ => x.round_ties_even(),
    }
}

impl Sim {
    /// OP-FP: the subset the translator emits (round to nearest even for arithmetic).
    fn op_fp(&mut self, i: u32, rd: usize, rs1: usize, rs2: usize, rm: u32) -> Option<()> {
        let f5 = i >> 27;
        let d = (i >> 25) & 3 == 1;
        let (x, y) = (self.f[rs1], self.f[rs2]);
        let fd = |v: u64| f64::from_bits(v);
        let fs = |v: u64| f32::from_bits(v as u32);
        let rmode = if rm == 7 { (self.fcsr >> 5) & 7 } else { rm };
        match f5 {
            0x00..=0x03 | 0x0b => {
                self.f[rd] = if d {
                    let (a, b) = (fd(x), fd(y));
                    canon_d(match f5 {
                        0 => a + b,
                        1 => a - b,
                        2 => a * b,
                        3 => a / b,
                        _ => a.sqrt(),
                    })
                } else {
                    let (a, b) = (fs(x), fs(y));
                    canon_s(match f5 {
                        0 => a + b,
                        1 => a - b,
                        2 => a * b,
                        3 => a / b,
                        _ => a.sqrt(),
                    })
                };
            }
            0x04 => {
                let sbit = if d { 1u64 << 63 } else { 1 << 31 };
                let sign = match rm {
                    0 => y & sbit,
                    1 => !y & sbit,
                    2 => (x ^ y) & sbit,
                    _ => return None,
                };
                let v = (x & !sbit) | sign;
                self.f[rd] = if d { v } else { 0xffff_ffff_0000_0000 | (v & 0xffff_ffff) };
            }
            0x08 => {
                self.f[rd] = if d { canon_d(fs(x) as f64) } else { canon_s(fd(x) as f32) };
            }
            0x14 => {
                let (a, b) = if d { (fd(x), fd(y)) } else { (fs(x) as f64, fs(y) as f64) };
                let r = match rm {
                    2 => a == b,
                    1 => a < b,
                    0 => a <= b,
                    _ => return None,
                };
                self.w(rd, r as u64);
            }
            0x18 => {
                let v = if d { fd(x) } else { fs(x) as f64 };
                let r = if v.is_nan() { f64::INFINITY } else { round_mode(v, rmode) };
                let out = match rs2 {
                    0 => (r as i32) as i64 as u64,
                    1 => (r as u32) as i32 as i64 as u64,
                    2 => r as i64 as u64,
                    3 => r as u64,
                    _ => return None,
                };
                self.w(rd, out);
            }
            0x1a => {
                let a = self.x[rs1];
                self.f[rd] = match (rs2, d) {
                    (0, true) => (a as i32 as f64).to_bits(),
                    (1, true) => (a as u32 as f64).to_bits(),
                    (2, true) => (a as i64 as f64).to_bits(),
                    (3, true) => (a as f64).to_bits(),
                    (0, false) => canon_s(a as i32 as f32),
                    (1, false) => canon_s(a as u32 as f32),
                    (2, false) => canon_s(a as i64 as f32),
                    (3, false) => canon_s(a as f32),
                    _ => return None,
                };
            }
            0x1c if rm == 0 => {
                let v = if d { x } else { x as u32 as i32 as i64 as u64 };
                self.w(rd, v);
            }
            0x1e if rm == 0 => {
                let a = self.x[rs1];
                self.f[rd] = if d { a } else { 0xffff_ffff_0000_0000 | (a & 0xffff_ffff) };
            }
            _ => return None,
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rv::asm::*;

    fn run(a: &mut Asm, args: &[u64]) -> u64 {
        a.ret();
        a.finish();
        let code = a.code.clone();
        let mut s = Sim::new();
        unsafe { s.call(code.as_ptr() as u64, args, 100_000).unwrap() }
    }

    #[test]
    fn li_values() {
        let mut vals: Vec<i64> = vec![
            0, 1, -1, 2047, -2048, 2048, -2049, 0x7fff_f800, 0x7fff_ffff, -0x8000_0000, 0x8000_0000, 0xffff_ffff,
            0x1_0000_0000, 0x1234_5678_9abc_def0, -0x1234_5678_9abc_def0, i64::MAX, i64::MIN, 0x0f0f_0f0f_0f0f_0f0f,
            0x5555_5555_5555_5555, 0x3333_3333_3333_3333, 0xff00_0000_0000_0000u64 as i64, 0x7ff0_0000_0000_0000,
        ];
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..2000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let shift = (x >> 58) as u32;
            vals.push((x as i64) >> shift);
            vals.push(((x & 0xffff) as i64) << (x >> 59));
        }
        for v in vals {
            let mut a = Asm::new();
            a.li(A0, v);
            assert!(a.code.len() <= 8, "li {v:#x} took {} insns", a.code.len());
            assert_eq!(run(&mut a, &[]), v as u64, "li {v:#x}");
        }
    }

    #[test]
    fn known_encodings() {
        // Encodings checked against the GNU/LLVM assembler.
        let mut a = Asm::new();
        a.add(A0, A1, A2); // 00c58533
        a.addi(T0, T1, -1); // fff30293
        a.ld(A0, A0, 8); // 00853503
        a.sd(T0, A0, 264); // 10553423
        a.rev8(A0, A0); // 6b855513
        a.add_uw(A0, A1, ZERO); // 0805853b
        a.andn(A0, A1, A2); // 40c5f533
        a.clz(A0, A1); // 60059513
        a.sext_b(A0, A1); // 60459513
        a.zext_h(A0, A1); // 0805c53b
        a.rori(A0, A1, 3); // 6035d513
        a.slli_uw(A0, A1, 2); // 0825951b
        a.sh3add(A0, A1, A2); // 20c5e533
        a.mulhu(A0, A1, A2); // 02c5b533
        a.divuw(A0, A1, A2); // 02c5d53b
        a.srai(A0, A1, 63); // 43f5d513
        a.lr(true, A0, A1, true, false); // 1405b52f  lr.d.aq a0,(a1)
        a.sc(true, A0, A2, A1, false, true); // 1ac5b52f  sc.d.rl a0,a2,(a1)
        a.rdtime(A0); // c0102573
        a.fence_rw_rw(); // 0330000f
        a.fadd(true, 0, 1, 2); // fadd.d ft0, ft1, ft2 (dyn)
        a.fld(1, A0, 384);
        a.fsw(2, A0, 388);
        a.fma(0x43, true, 0, 1, 2, 3); // fmadd.d ft0, ft1, ft2, ft3 (dyn)
        a.fcvt_to_int(true, true, false, A0, 1, 1); // fcvt.l.d a0, ft1, rtz
        a.feq(true, A0, 1, 2);
        a.csrrw(ZERO, 2, A0); // fsrm a0
        a.fcvt_fp(false, 0, 1); // fcvt.s.d ft0, ft1 (dyn)
        a.fsqrt(false, 0, 1);
        a.fsgnjn(true, 0, 1, 1); // fneg.d
        a.fcvt_from_int(true, true, true, 0, A0); // fcvt.d.lu ft0, a0 (dyn)
        a.fmv_x(true, A0, 0);
        a.flt(false, A0, 1, 2);
        let want = [
            0x00c58533u32, 0xfff30293, 0x00853503, 0x10553423, 0x6b855513, 0x0805853b, 0x40c5f533, 0x60059513,
            0x60459513, 0x0805c53b, 0x6035d513, 0x0825951b, 0x20c5e533, 0x02c5b533, 0x02c5d53b, 0x43f5d513,
            0x1405b52f, 0x1ac5b52f, 0xc0102573, 0x0330000f, 0x0220f053, 0x18053087, 0x18252227, 0x1a20f043,
            0xc2209553, 0xa220a553, 0x00251073, 0x4010f053, 0x5800f053, 0x22109053, 0xd2357053, 0xe2000553,
            0xa0209553,
        ];
        for (k, (&g, &w)) in a.code.iter().zip(want.iter()).enumerate() {
            assert_eq!(g, w, "insn {k}: got {g:08x} want {w:08x}");
        }
    }

    #[test]
    fn branches_and_labels() {
        let mut a = Asm::new();
        let l1 = a.label();
        let l2 = a.label();
        a.li(A0, 5);
        a.li(A1, 0);
        a.bind(l1);
        a.beqz(A0, l2);
        a.add(A1, A1, A0);
        a.addi(A0, A0, -1);
        a.j(l1);
        a.bind(l2);
        a.mv(A0, A1);
        assert_eq!(run(&mut a, &[]), 15);
    }
}
