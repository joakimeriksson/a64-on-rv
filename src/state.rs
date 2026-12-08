//! Guest CPU state as seen by translated code.
//!
//! Translated code addresses this struct through a host register, with the byte offsets
//! below; everything sits within the reach of a 12-bit load/store offset.

/// Exit reasons returned by a translated block (in a0).
pub mod exit {
    /// Branch: `pc` holds the next guest PC.
    pub const BRANCH: u64 = 0;
    /// SVC: `pc` is the instruction after the SVC, `exit_info` the SVC immediate.
    pub const SVC: u64 = 1;
    /// Undefined or unsupported instruction at `pc`; `exit_info` = encoding.
    pub const UNDEF: u64 = 2;
    /// BRK at `pc`; `exit_info` = immediate.
    pub const BRK: u64 = 3;
    /// IC IVAU: `pc` is the next guest PC, `exit_info` the address whose translations
    /// must go.
    pub const SYNC: u64 = 4;
    /// A synchronous signal was taken in translated code (set by the fault handler, which
    /// abandons the block); `pc` is the faulting instruction.
    pub const SIGNAL: u64 = 5;
}

#[repr(C, align(16))]
#[derive(Clone)]
pub struct CpuState {
    /// X0..X30, and SP at index 31.
    pub x: [u64; 32],
    pub pc: u64,
    /// NZCV flags, one per word, each 0 or 1.
    pub n: u64,
    pub z: u64,
    pub c: u64,
    pub v: u64,
    pub tpidr: u64,
    pub exit_info: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    /// Exclusive monitor: address (u64::MAX = none), value loaded, size (log2 bytes).
    pub excl_addr: u64,
    pub excl_val: u64,
    pub excl_size: u64,
    /// CNTFRQ_EL0 value (the host timer frequency).
    pub cntfrq: u64,
    /// Address of the SIMD/FP interpreter (`a64::simd::helper`), called by translated code.
    pub h_simd: u64,
    /// Address of the chainable exit stub a block left through (0 for other exits).
    pub last_exit: u64,
    pub _pad: [u64; 1],
    /// V0..V31 as (low, high) 64-bit halves.
    pub vreg: [[u64; 2]; 32],
    /// Non-zero: leave translated code at the next chained branch (a signal is pending).
    pub interrupt: u64,
    /// Host stack pointer at block entry (to abandon a block from a signal handler).
    pub host_sp: u64,
    /// The thread's lookup table for indirect branches: 1 << FAST_BITS (guest pc, host code)
    /// pairs, indexed by bits FAST_BITS+1..2 of the guest pc (translated code exits on a miss).
    pub fast_table: u64,
    pub _pad2: u64,
    /// Constants for the translated SIMD code (one load instead of materializing them).
    pub consts: [u64; 16],
}

/// `CpuState::consts`, by index.
pub const CONSTS: [u64; 16] = [
    0x8080_8080_8080_8080, // 0: lane sign bits, 8-bit lanes
    0x8000_8000_8000_8000, // 1: 16
    0x8000_0000_8000_0000, // 2: 32
    0x8000_0000_0000_0000, // 3: 64
    0x0101_0101_0101_0101, // 4: lane ones, 8-bit lanes
    0x0001_0001_0001_0001, // 5: 16
    0x0000_0001_0000_0001, // 6: 32
    0x0000_0000_0000_0001, // 7: 64
    0x00ff_00ff_00ff_00ff, // 8: low bytes of 16-bit lanes
    0x0000_ffff_0000_ffff, // 9: low halves of 32-bit lanes
    0x5555_5555_5555_5555, // 10
    0x3333_3333_3333_3333, // 11
    0x0f0f_0f0f_0f0f_0f0f, // 12
    0x0000_0000_ffff_ffff, // 13
    0,
    0,
];
pub const K_SIGN: usize = 0;
pub const K_ONES: usize = 4;
pub const K_M8_16: usize = 8;
pub const K_M16_32: usize = 9;
pub const K_55: usize = 10;
pub const K_33: usize = 11;
pub const K_0F: usize = 12;

/// log2 of the entries in a thread's indirect-branch lookup table (`CpuState::fast_table`).
pub const FAST_BITS: u32 = 16;

pub const OFF_X: i32 = 0;
pub const OFF_SP: i32 = 31 * 8;
pub const OFF_PC: i32 = 256;
pub const OFF_N: i32 = 264;
pub const OFF_Z: i32 = 272;
pub const OFF_C: i32 = 280;
pub const OFF_V: i32 = 288;
pub const OFF_TPIDR: i32 = 296;
pub const OFF_EXIT_INFO: i32 = 304;
pub const OFF_FPCR: i32 = 312;
pub const OFF_FPSR: i32 = 320;
pub const OFF_EXCL_ADDR: i32 = 328;
pub const OFF_EXCL_VAL: i32 = 336;
pub const OFF_EXCL_SIZE: i32 = 344;
pub const OFF_CNTFRQ: i32 = 352;
pub const OFF_H_SIMD: i32 = 360;
pub const OFF_LAST_EXIT: i32 = 368;
pub const OFF_VREG: i32 = 384;
pub const OFF_INTERRUPT: i32 = 896;
pub const OFF_HOST_SP: i32 = 904;
pub const OFF_FAST_TABLE: i32 = 912;
pub const OFF_CONSTS: i32 = 928;

impl Default for CpuState {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuState {
    pub fn new() -> Self {
        CpuState {
            x: [0; 32],
            pc: 0,
            n: 0,
            z: 0,
            c: 0,
            v: 0,
            tpidr: 0,
            exit_info: 0,
            fpcr: 0,
            fpsr: 0,
            excl_addr: u64::MAX,
            excl_val: 0,
            excl_size: 0,
            cntfrq: 0,
            h_simd: 0,
            last_exit: 0,
            _pad: [0; 1],
            vreg: [[0; 2]; 32],
            interrupt: 0,
            host_sp: 0,
            fast_table: 0,
            _pad2: 0,
            consts: CONSTS,
        }
    }

    /// NZCV packed as in the PSTATE / the NZCV system register (bits 31..28).
    pub fn nzcv(&self) -> u64 {
        (self.n << 31) | (self.z << 30) | (self.c << 29) | (self.v << 28)
    }

    pub fn set_nzcv(&mut self, v: u64) {
        self.n = (v >> 31) & 1;
        self.z = (v >> 30) & 1;
        self.c = (v >> 29) & 1;
        self.v = (v >> 28) & 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn offsets() {
        assert_eq!(offset_of!(CpuState, x) as i32, OFF_X);
        assert_eq!(offset_of!(CpuState, pc) as i32, OFF_PC);
        assert_eq!(offset_of!(CpuState, n) as i32, OFF_N);
        assert_eq!(offset_of!(CpuState, z) as i32, OFF_Z);
        assert_eq!(offset_of!(CpuState, c) as i32, OFF_C);
        assert_eq!(offset_of!(CpuState, v) as i32, OFF_V);
        assert_eq!(offset_of!(CpuState, tpidr) as i32, OFF_TPIDR);
        assert_eq!(offset_of!(CpuState, exit_info) as i32, OFF_EXIT_INFO);
        assert_eq!(offset_of!(CpuState, fpcr) as i32, OFF_FPCR);
        assert_eq!(offset_of!(CpuState, fpsr) as i32, OFF_FPSR);
        assert_eq!(offset_of!(CpuState, excl_addr) as i32, OFF_EXCL_ADDR);
        assert_eq!(offset_of!(CpuState, excl_val) as i32, OFF_EXCL_VAL);
        assert_eq!(offset_of!(CpuState, excl_size) as i32, OFF_EXCL_SIZE);
        assert_eq!(offset_of!(CpuState, cntfrq) as i32, OFF_CNTFRQ);
        assert_eq!(offset_of!(CpuState, h_simd) as i32, OFF_H_SIMD);
        assert_eq!(offset_of!(CpuState, last_exit) as i32, OFF_LAST_EXIT);
        assert_eq!(offset_of!(CpuState, vreg) as i32, OFF_VREG);
        assert_eq!(offset_of!(CpuState, interrupt) as i32, OFF_INTERRUPT);
        assert_eq!(offset_of!(CpuState, host_sp) as i32, OFF_HOST_SP);
        assert_eq!(offset_of!(CpuState, fast_table) as i32, OFF_FAST_TABLE);
        assert_eq!(offset_of!(CpuState, consts) as i32, OFF_CONSTS);
        assert!(std::mem::size_of::<CpuState>() <= 2048);
    }
}
