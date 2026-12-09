//! Differential test: random A64 instructions run natively on an AArch64 host (the reference:
//! real hardware) and through the translator (RV64 code run in the RV64 simulator). The
//! register file, SP, NZCV and a memory buffer must match afterwards.
//!
//! Runs only on aarch64 macOS (MAP_JIT); elsewhere the tests are empty.

#![cfg(all(target_arch = "aarch64", target_os = "macos"))]

use a64rv::a64::decode::{decode, Addr, Extend, Inst, LsKind, Writeback, SP, ZR};
use a64rv::rv::sim::Sim;
use a64rv::state::{exit, CpuState};
use a64rv::translate::translate_block;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn pthread_jit_write_protect_np(enabled: i32);
    fn sys_icache_invalidate(start: *mut u8, len: usize);
}

const PROT_RWX: i32 = 7;
const MAP_PRIVATE: i32 = 2;
const MAP_ANON: i32 = 0x1000;
const MAP_JIT: i32 = 0x800;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct OState {
    x: [u64; 31],
    sp: u64,
    nzcv: u64,
    host_sp: u64,
    /// V0..V31 (low, high), at offset 272
    v: [[u64; 2]; 32],
}

const CODE_SIZE: usize = 64 * 1024;

struct Jit {
    base: *mut u8,
}

// Registers the random instructions may use: not x18 (platform register on macOS), not x28
// (holds the state pointer in the harness).
const OK_REGS: [u32; 30] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25, 26, 27, 29, 30, 31];

fn ldr_x(t: u32, n: u32, off: u32) -> u32 {
    0xf940_0000 | ((off / 8) << 10) | (n << 5) | t
}
fn str_x(t: u32, n: u32, off: u32) -> u32 {
    0xf900_0000 | ((off / 8) << 10) | (n << 5) | t
}
fn stp_x(t: u32, t2: u32, n: u32, off: i32) -> u32 {
    0xa900_0000 | ((((off / 8) as u32) & 0x7f) << 15) | (t2 << 10) | (n << 5) | t
}
fn stp_q(t: u32, t2: u32, n: u32, off: u32) -> u32 {
    0xad00_0000 | (((off / 16) & 0x7f) << 15) | (t2 << 10) | (n << 5) | t
}
fn ldp_q(t: u32, t2: u32, n: u32, off: u32) -> u32 {
    0xad40_0000 | (((off / 16) & 0x7f) << 15) | (t2 << 10) | (n << 5) | t
}
fn ldp_x(t: u32, t2: u32, n: u32, off: i32) -> u32 {
    0xa940_0000 | ((((off / 8) as u32) & 0x7f) << 15) | (t2 << 10) | (n << 5) | t
}

impl Jit {
    fn new() -> Jit {
        let base = unsafe { mmap(std::ptr::null_mut(), CODE_SIZE, PROT_RWX, MAP_PRIVATE | MAP_ANON | MAP_JIT, -1, 0) };
        assert!(!base.is_null() && base as isize != -1, "mmap MAP_JIT failed");
        Jit { base }
    }

    /// Lay out prologue + snippet + epilogue; returns (entry, snippet start, snippet end).
    fn load(&self, snippet: &[u32]) -> (u64, u64, u64) {
        let mut c: Vec<u32> = Vec::new();
        c.push(0xa9ba_7bfd); // stp x29, x30, [sp, #-96]!
        c.push(stp_x(19, 20, 31, 16));
        c.push(stp_x(21, 22, 31, 32));
        c.push(stp_x(23, 24, 31, 48));
        c.push(stp_x(25, 26, 31, 64));
        c.push(stp_x(27, 28, 31, 80));
        c.push(0x6dbf_27e8); // stp d8, d9, [sp, #-16]!
        c.push(0x6dbf_2fea); // stp d10, d11, [sp, #-16]!
        c.push(0x6dbf_37ec); // stp d12, d13, [sp, #-16]!
        c.push(0x6dbf_3fee); // stp d14, d15, [sp, #-16]!
        c.push(0xaa00_03fc); // mov x28, x0
        c.push(0x9100_03e9); // add x9, sp, #0
        c.push(str_x(9, 28, 264));
        c.push(ldr_x(9, 28, 256));
        c.push(0xd51b_4209); // msr nzcv, x9
        c.push(ldr_x(9, 28, 248));
        c.push(0x9100_013f); // add sp, x9, #0
        for q in (0..32).step_by(2) {
            c.push(ldp_q(q, q + 1, 28, 272 + q * 16));
        }
        for r in OK_REGS.iter().copied().filter(|&r| r != 31) {
            c.push(ldr_x(r, 28, r * 8));
        }
        let start = c.len();
        c.extend_from_slice(snippet);
        let end = c.len();
        for r in OK_REGS.iter().copied().filter(|&r| r != 31) {
            c.push(str_x(r, 28, r * 8));
        }
        for q in (0..32).step_by(2) {
            c.push(stp_q(q, q + 1, 28, 272 + q * 16));
        }
        c.push(0x9100_03e9); // add x9, sp, #0
        c.push(str_x(9, 28, 248));
        c.push(0xd53b_4209); // mrs x9, nzcv
        c.push(str_x(9, 28, 256));
        c.push(ldr_x(9, 28, 264));
        c.push(0x9100_013f); // add sp, x9, #0
        c.push(0x6cc1_3fee); // ldp d14, d15, [sp], #16
        c.push(0x6cc1_37ec); // ldp d12, d13, [sp], #16
        c.push(0x6cc1_2fea); // ldp d10, d11, [sp], #16
        c.push(0x6cc1_27e8); // ldp d8, d9, [sp], #16
        c.push(ldp_x(19, 20, 31, 16));
        c.push(ldp_x(21, 22, 31, 32));
        c.push(ldp_x(23, 24, 31, 48));
        c.push(ldp_x(25, 26, 31, 64));
        c.push(ldp_x(27, 28, 31, 80));
        c.push(0xa8c6_7bfd); // ldp x29, x30, [sp], #96
        c.push(0xd65f_03c0); // ret
        unsafe {
            pthread_jit_write_protect_np(0);
            std::ptr::copy_nonoverlapping(c.as_ptr() as *const u8, self.base, c.len() * 4);
            pthread_jit_write_protect_np(1);
            sys_icache_invalidate(self.base, c.len() * 4);
        }
        let b = self.base as u64;
        (b, b + 4 * start as u64, b + 4 * end as u64)
    }

    fn run_native(&self, entry: u64, st: &mut OState) {
        let f: extern "C" fn(*mut OState) = unsafe { std::mem::transmute(entry) };
        f(st);
    }
}

/// Run guest code [start, end) through the translator in the simulator.
const HELPER_MAGIC: u64 = 0xfeed_0000_0000;

fn run_translated(start: u64, end: u64, st: &mut CpuState) -> Result<(), String> {
    let mut sim = Sim::new();
    let mut stack = vec![0u64; 512];
    sim.x[2] = stack.as_mut_ptr() as u64 + 8 * 512;
    st.h_simd = HELPER_MAGIC;
    sim.hostcalls.push((
        HELPER_MAGIC,
        Box::new(|a: &[u64; 8]| unsafe { a64rv::a64::simd::helper(a[0] as *mut CpuState, a[1] as u32, a[2]) as u64 }),
    ));
    st.pc = start;
    // blocks run through the entry trampoline, as in the runtime
    let mut tramp = a64rv::rv::asm::Asm::new();
    let t = a64rv::translate::emit_trampoline(&mut tramp);
    let mut blocks = 0;
    while st.pc != end {
        blocks += 1;
        if blocks > 64 {
            return Err("too many blocks".into());
        }
        let fetch = |a: u64| if a >= start && a < end { Some(unsafe { (a as *const u32).read() }) } else { None };
        let blk = translate_block(st.pc, &fetch).ok_or_else(|| format!("cannot fetch at {:#x}", st.pc))?;
        let enter = tramp.code.as_ptr() as u64 + 4 * t.enter as u64;
        let r = unsafe { sim.call(enter, &[st as *mut CpuState as u64, st.pc, blk.code.as_ptr() as u64], 100_000) }
            .map_err(|e| format!("sim error {e:?}"))?;
        if r != exit::BRANCH {
            return Err(format!("block exit {r} at pc {:#x} info {:#x}", st.pc, st.exit_info));
        }
    }
    Ok(())
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// A random value with a bias towards interesting edge cases.
    fn value(&mut self) -> u64 {
        match self.below(8) {
            0 => 0,
            1 => u64::MAX,
            2 => 0x8000_0000_0000_0000 + self.below(3) - 1,
            3 => 0x8000_0000 + self.below(3) - 1,
            4 => 0xffff_ffff,
            5 => self.below(64),
            6 => (self.next() as u32) as u64,
            _ => self.next(),
        }
    }
}

/// 64 bits of vector register: random bits, or doubles / pairs of singles that are
/// interesting for floating point (small integers, fractions, zeros, infinities, NaNs).
fn fp_lanes(rng: &mut Rng) -> u64 {
    let d = |rng: &mut Rng| -> f64 {
        match rng.below(12) {
            0 => 0.0,
            1 => -0.0,
            2 => f64::INFINITY,
            3 => f64::NEG_INFINITY,
            4 => f64::from_bits(0x7ff8_0000_0000_0000 | (rng.next() & 0xffff)),
            5 => f64::from_bits(0x7ff0_0000_0000_0001 | (rng.next() & 0xffff)),
            6 => (rng.below(2001) as f64 - 1000.0) / 8.0,
            7 => (rng.next() as i64 as f64) / 1e9,
            8 => f64::from_bits(rng.next() & 0x000f_ffff_ffff_ffff),
            _ => (rng.below(200) as f64 - 100.0) * 1.37,
        }
    };
    match rng.below(4) {
        0 => rng.next(),
        1 | 2 => d(rng).to_bits(),
        _ => {
            let a = d(rng) as f32;
            let b = d(rng) as f32;
            (a.to_bits() as u64) | ((b.to_bits() as u64) << 32)
        }
    }
}

const BUF: usize = 128 * 1024;
const BUF_MID: usize = 48 * 1024;

fn set_reg_field(w: u32, lo: u32, rng: &mut Rng) -> u32 {
    let r = OK_REGS[rng.below(OK_REGS.len() as u64) as usize];
    (w & !(31 << lo)) | (r << lo)
}

struct Template {
    name: &'static str,
    mask: u32,
    value: u32,
    regs: &'static [u32],
}

const DP: &[Template] = &[
    Template { name: "adr", mask: 0x1f00_0000, value: 0x1000_0000, regs: &[0] },
    Template { name: "addsub-imm", mask: 0x1f80_0000, value: 0x1100_0000, regs: &[0, 5] },
    Template { name: "logic-imm", mask: 0x1f80_0000, value: 0x1200_0000, regs: &[0, 5] },
    Template { name: "movwide", mask: 0x1f80_0000, value: 0x1280_0000, regs: &[0] },
    Template { name: "bitfield", mask: 0x1f80_0000, value: 0x1300_0000, regs: &[0, 5] },
    Template { name: "extr", mask: 0x1f80_0000, value: 0x1380_0000, regs: &[0, 5, 16] },
    Template { name: "logic-reg", mask: 0x1f00_0000, value: 0x0a00_0000, regs: &[0, 5, 16] },
    Template { name: "addsub-reg", mask: 0x1f20_0000, value: 0x0b00_0000, regs: &[0, 5, 16] },
    Template { name: "addsub-ext", mask: 0x1f20_0000, value: 0x0b20_0000, regs: &[0, 5, 16] },
    Template { name: "adc", mask: 0x1fe0_0000, value: 0x1a00_0000, regs: &[0, 5, 16] },
    Template { name: "ccmp", mask: 0x1fe0_0000, value: 0x1a40_0000, regs: &[5, 16] },
    Template { name: "csel", mask: 0x1fe0_0000, value: 0x1a80_0000, regs: &[0, 5, 16] },
    Template { name: "dp12", mask: 0x1fe0_0000, value: 0x1ac0_0000, regs: &[0, 5, 16] },
    Template { name: "dp3", mask: 0x1f00_0000, value: 0x1b00_0000, regs: &[0, 5, 16, 10] },
    Template { name: "crc32", mask: 0x7fe0_e000, value: 0x1ac0_4000, regs: &[0, 5, 16] },
    Template { name: "simd-copy", mask: 0x9fe0_8400, value: 0x0e00_0400, regs: &[0, 5] },
    Template { name: "simd-modimm", mask: 0x9ff8_0c00, value: 0x0f00_0400, regs: &[] },
    Template { name: "simd-logic", mask: 0x9f20_fc00, value: 0x0e20_1c00, regs: &[] },
    Template { name: "fmov-gen", mask: 0x7f20_fc00, value: 0x1e20_0000, regs: &[0, 5] },
    Template { name: "fmov-reg", mask: 0xff3f_fc00, value: 0x1e20_4000, regs: &[] },
];

const SIMD: &[Template] = &[
    Template { name: "simd-3same", mask: 0x9f20_0400, value: 0x0e20_0400, regs: &[] },
    Template { name: "simd-3same-scalar", mask: 0xdf20_0400, value: 0x5e20_0400, regs: &[] },
    Template { name: "simd-2misc", mask: 0x9f3e_0c00, value: 0x0e20_0800, regs: &[] },
    Template { name: "simd-2misc-scalar", mask: 0xdf3e_0c00, value: 0x5e20_0800, regs: &[] },
    Template { name: "simd-across", mask: 0x9f3e_0c00, value: 0x0e30_0800, regs: &[] },
    Template { name: "simd-pairwise-scalar", mask: 0xdf3e_0c00, value: 0x5e30_0800, regs: &[] },
    Template { name: "simd-3diff", mask: 0x9f20_0c00, value: 0x0e20_0000, regs: &[] },
    Template { name: "simd-shift", mask: 0x9f80_0400, value: 0x0f00_0400, regs: &[] },
    Template { name: "simd-shift-scalar", mask: 0xdf80_0400, value: 0x5f00_0400, regs: &[] },
    Template { name: "simd-indexed", mask: 0x9f00_0400, value: 0x0f00_0000, regs: &[] },
    Template { name: "simd-indexed-scalar", mask: 0xdf00_0400, value: 0x5f00_0000, regs: &[] },
    Template { name: "simd-permute", mask: 0xbf20_8c00, value: 0x0e00_0800, regs: &[] },
    Template { name: "simd-ext", mask: 0xbfe0_8400, value: 0x2e00_0000, regs: &[] },
    Template { name: "simd-tbl", mask: 0xbfe0_8c00, value: 0x0e00_0000, regs: &[] },
    Template { name: "simd-scalar-dup", mask: 0xffe0_fc00, value: 0x5e00_0400, regs: &[] },
    Template { name: "crypto-aes", mask: 0xffff_cc00, value: 0x4e28_4800, regs: &[] },
    Template { name: "crypto-sha-3reg", mask: 0xffe0_8c00, value: 0x5e00_0000, regs: &[] },
    Template { name: "crypto-sha-2reg", mask: 0xfffe_0c00, value: 0x5e28_0800, regs: &[] },
    Template { name: "crypto-sha512h", mask: 0xffe0_fc00, value: 0xce60_8000, regs: &[] },
    Template { name: "crypto-sha512h2", mask: 0xffe0_fc00, value: 0xce60_8400, regs: &[] },
    Template { name: "crypto-sha512su1", mask: 0xffe0_fc00, value: 0xce60_8800, regs: &[] },
    Template { name: "crypto-rax1", mask: 0xffe0_fc00, value: 0xce60_8c00, regs: &[] },
    Template { name: "crypto-sha512su0", mask: 0xffff_fc00, value: 0xcec0_8000, regs: &[] },
    Template { name: "crypto-eor3", mask: 0xffe0_8000, value: 0xce00_0000, regs: &[] },
    Template { name: "crypto-bcax", mask: 0xffe0_8000, value: 0xce20_0000, regs: &[] },
    Template { name: "crypto-xar", mask: 0xffe0_0000, value: 0xce80_0000, regs: &[] },
    Template { name: "pmull-64", mask: 0xbfe0_fc00, value: 0x0ee0_e000, regs: &[] },
];

const FP: &[Template] = &[
    Template { name: "fp-1src", mask: 0xff20_7c00, value: 0x1e20_4000, regs: &[] },
    Template { name: "fp-2src", mask: 0xff20_0c00, value: 0x1e20_0800, regs: &[] },
    Template { name: "fp-3src", mask: 0xff00_0000, value: 0x1f00_0000, regs: &[] },
    Template { name: "fp-cmp", mask: 0xff20_fc07, value: 0x1e20_2000, regs: &[] },
    Template { name: "fp-ccmp", mask: 0xff20_0c00, value: 0x1e20_0400, regs: &[] },
    Template { name: "fp-csel", mask: 0xff20_0c00, value: 0x1e20_0c00, regs: &[] },
    Template { name: "fp-imm", mask: 0xff20_1fe0, value: 0x1e20_1000, regs: &[] },
    Template { name: "fp-cvt", mask: 0x7f20_fc00, value: 0x1e20_0000, regs: &[0, 5] },
    Template { name: "fp-fixed", mask: 0x7f20_0000, value: 0x1e00_0000, regs: &[0, 5] },
];

const MEM: &[Template] = &[
    Template { name: "ldst", mask: 0x3e00_0000, value: 0x3800_0000, regs: &[0, 5] },
    Template { name: "ldst-pair", mask: 0x3e00_0000, value: 0x2800_0000, regs: &[0, 5, 10] },
    Template { name: "ldst-simd", mask: 0x3e00_0000, value: 0x3c00_0000, regs: &[0, 5] },
    Template { name: "ldst-pair-simd", mask: 0x3e00_0000, value: 0x2c00_0000, regs: &[0, 5, 10] },
    Template { name: "ld1-multi", mask: 0xbfbf_0000, value: 0x0c00_0000, regs: &[5] },
    Template { name: "ld1-multi-post", mask: 0xbfa0_0000, value: 0x0c80_0000, regs: &[5, 16] },
    Template { name: "ld1-single", mask: 0xbf9f_0000, value: 0x0d00_0000, regs: &[5] },
    Template { name: "ld1-single-post", mask: 0xbf80_0000, value: 0x0d80_0000, regs: &[5, 16] },
];

fn init_state(rng: &mut Rng) -> OState {
    let mut st = OState { x: [0; 31], sp: 0, nzcv: (rng.below(16)) << 28, host_sp: 0, v: [[0; 2]; 32] };
    for r in 0..31 {
        st.x[r] = rng.value();
    }
    for q in 0..32 {
        st.v[q] = [fp_lanes(rng), fp_lanes(rng)];
    }
    st.sp = rng.next() & !15;
    st
}

fn to_cpu(o: &OState) -> CpuState {
    let mut c = CpuState::new();
    c.x[..31].copy_from_slice(&o.x);
    c.x[31] = o.sp;
    c.set_nzcv(o.nzcv);
    c.vreg = o.v;
    c
}

fn compare(word: u32, what: &str, o: &OState, c: &CpuState) -> Result<(), String> {
    let mut errs = String::new();
    for r in OK_REGS.iter().copied().filter(|&r| r != 31) {
        if o.x[r as usize] != c.x[r as usize] {
            errs += &format!("  x{r}: native {:#x} translated {:#x}\n", o.x[r as usize], c.x[r as usize]);
        }
    }
    if o.sp != c.x[31] {
        errs += &format!("  sp: native {:#x} translated {:#x}\n", o.sp, c.x[31]);
    }
    for q in 0..32 {
        if o.v[q] != c.vreg[q] {
            errs += &format!("  v{q}: native {:x?} translated {:x?}\n", o.v[q], c.vreg[q]);
        }
    }
    if o.nzcv != c.nzcv() {
        errs += &format!("  nzcv: native {:#x} translated {:#x}\n", o.nzcv, c.nzcv());
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(format!("{what} {word:08x} {:?}\n{errs}", decode(word)))
    }
}

/// Run one snippet both ways from the same state and memory contents; returns an error
/// description on mismatch.
fn check(jit: &Jit, snippet: &[u32], init: &OState, buf: &mut [u8], fill: u64, what: &str) -> Result<(), String> {
    let refill = |buf: &mut [u8]| {
        let mut r = Rng(fill | 1);
        for b in buf.iter_mut() {
            *b = r.next() as u8;
        }
    };
    let (entry, start, end) = jit.load(snippet);
    if std::env::var_os("DIFF_TRACE").is_some() {
        eprintln!("{what} {:08x?} {:?}", snippet, decode(snippet[0]));
    }
    refill(buf);
    let mut o = *init;
    jit.run_native(entry, &mut o);
    // A store-exclusive may fail spuriously on real hardware; retry those.
    let mut tries = 0;
    while what == "excl" && snippet.len() == 3 && o.x[3] == 1 && tries < 20 {
        refill(buf);
        o = *init;
        jit.run_native(entry, &mut o);
        tries += 1;
    }
    let native_mem = buf.to_vec();

    refill(buf);
    let mut c = to_cpu(init);
    run_translated(start, end, &mut c).map_err(|e| format!("{what} {:08x?}: {e}", snippet))?;
    compare(snippet[0], what, &o, &c)?;
    if native_mem != buf {
        let k = native_mem.iter().zip(buf.iter()).position(|(a, b)| a != b).unwrap();
        return Err(format!(
            "{what} {:08x} {:?}: memory differs at buffer offset {k:#x}: native {:#x} translated {:#x}",
            snippet[0],
            decode(snippet[0]),
            native_mem[k],
            buf[k]
        ));
    }
    Ok(())
}

fn fuzz(templates: &[Template], iters: usize, seed: u64, mem: bool) {
    let jit = Jit::new();
    let mut buf = vec![0u8; BUF];
    let bufmid = buf.as_mut_ptr() as u64 + BUF_MID as u64;
    // DIFF_SEED / DIFF_ITERS vary the run (e.g. for longer fuzzing sessions).
    let seed = std::env::var("DIFF_SEED").ok().and_then(|v| v.parse::<u64>().ok()).map_or(seed, |s| seed ^ s.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let iters = std::env::var("DIFF_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(iters);
    let mut rng = Rng(seed | 1);
    let mut fails = Vec::new();
    let mut tested = 0;
    for _ in 0..iters {
        let t = &templates[rng.below(templates.len() as u64) as usize];
        let mut w = (rng.next() as u32 & !t.mask) | t.value;
        for &lo in t.regs {
            w = set_reg_field(w, lo, &mut rng);
        }
        let inst = decode(w);
        if inst == Inst::Undefined {
            continue;
        }
        let mut st = init_state(&mut rng);
        if mem {
            let ok = match inst {
                Inst::LdSt { kind, rt, addr, .. } => {
                    {
                        let is_v = matches!(kind, LsKind::LoadV | LsKind::StoreV);
                        match addr {
                            Addr::Imm { rn, wb, .. } => {
                                if wb != Writeback::None && rn == rt && rn != ZR && !is_v {
                                    false
                                } else {
                                    set(&mut st, rn, bufmid + rng.below(64));
                                    true
                                }
                            }
                            Addr::Reg { rn, rm, ext, .. } => {
                                if rn == rm || rm == 18 || rm == 28 {
                                    false
                                } else {
                                    set(&mut st, rn, bufmid + rng.below(64));
                                    let v = match ext {
                                        Extend::Sxtw | Extend::Sxtx => (rng.below(64) as i64 - 32) as u64,
                                        _ => rng.below(64),
                                    };
                                    // keep garbage in the upper half for the W extends
                                    let v = if matches!(ext, Extend::Uxtw | Extend::Sxtw) { v as u32 as u64 | (rng.next() << 32) } else { v };
                                    set(&mut st, rm, v);
                                    true
                                }
                            }
                            Addr::Literal { .. } => false,
                        }
                    }
                }
                Inst::Helper { word } => {
                    let rn = ((word >> 5) & 31) as u8;
                    let rm = ((word >> 16) & 31) as u8;
                    let post = word & (1 << 23) != 0;
                    if post && (rm == rn || rm == 18 || rm == 28) {
                        false
                    } else {
                        set(&mut st, if rn == 31 { SP } else { rn }, bufmid + rng.below(64));
                        if post && rm != 31 {
                            set(&mut st, rm, rng.below(64));
                        }
                        true
                    }
                }
                Inst::LdStPair { kind, rt, rt2, addr, .. } => {
                    let Addr::Imm { rn, wb, .. } = addr else { unreachable!() };
                    let is_v = matches!(kind, LsKind::LoadV | LsKind::StoreV);
                    if (matches!(kind, LsKind::Load | LsKind::LoadSx64 | LsKind::LoadV) && rt == rt2)
                        || (!is_v && wb != Writeback::None && (rn == rt || rn == rt2))
                    {
                        false
                    } else {
                        set(&mut st, rn, bufmid + rng.below(64));
                        true
                    }
                }
                _ => false,
            };
            if !ok {
                continue;
            }
            // SP-based accesses need an aligned SP on the native side.
            st.sp &= !15;
        }
        tested += 1;
        if let Err(e) = check(&jit, &[w], &st, &mut buf, rng.next(), t.name) {
            fails.push(e);
            if fails.len() > 20 {
                break;
            }
        }
    }
    if !fails.is_empty() {
        panic!("{} of {tested} instructions differ:\n{}", fails.len(), fails.join("\n"));
    }
    assert!(tested > iters / 4, "only {tested} instructions tested");
}

fn set(st: &mut OState, r: u8, v: u64) {
    if r == SP {
        st.sp = v & !15;
    } else if r != ZR {
        st.x[r as usize] = v;
    }
}

#[test]
fn diff_data_processing() {
    fuzz(DP, 40_000, 0x1234_5678_9abc_def1, false);
}

#[test]
fn diff_simd() {
    fuzz(SIMD, 60_000, 0x5151_aaaa_0303_7777, false);
}

#[test]
fn diff_fp() {
    fuzz(FP, 40_000, 0x0f0f_1234_9876_5555, false);
}

#[test]
fn diff_loads_stores() {
    fuzz(MEM, 40_000, 0x0fed_cba9_8765_4321, true);
}

/// Conditional branches: a branch over one instruction, both paths, all conditions.
#[test]
fn diff_branches() {
    let jit = Jit::new();
    let mut buf = vec![0u8; 64];
    let mut rng = Rng(77);
    let mut fails = Vec::new();
    let marker = 0x9100_0400; // add x0, x0, #1
    for k in 0..4000 {
        let w = match k % 4 {
            0 => 0x5400_0040 | (rng.below(16) as u32),                             // b.cond +8
            1 => 0x3400_0040 | ((rng.below(2) as u32) << 31) | ((rng.below(2) as u32) << 24) | 1, // cbz/cbnz x1/w1, +8
            2 => 0x3600_0041 | ((rng.below(2) as u32) << 24) | ((rng.below(32) as u32) << 19) | ((rng.below(2) as u32) << 31), // tbz/tbnz x1
            _ => 0x9400_0002, // bl +8 (x30 = next)
        };
        let st = init_state(&mut rng);
        if let Err(e) = check(&jit, &[w, marker, marker], &st, &mut buf, 1, "branch") {
            fails.push(e);
        }
    }
    assert!(fails.is_empty(), "{}", fails[..fails.len().min(10)].join("\n"));
}

/// Flag-setting instruction followed by flag readers in the same block.
/// CMP/SUBS/TST followed by B.cond, with the flags written again on both paths before
/// anything reads them: the translator turns the pair into one compare-and-branch.
#[test]
fn diff_fused_compare_branch() {
    let jit = Jit::new();
    let mut buf = vec![0u8; 64];
    let mut rng = Rng(0x00f0_5ed0);
    let iters = std::env::var("DIFF_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000usize);
    let mut fails = Vec::new();
    let reg = |rng: &mut Rng| OK_REGS[rng.below(OK_REGS.len() as u64 - 1) as usize]; // not 31
    let mut tested = 0;
    for _ in 0..iters {
        let sf = rng.below(2) as u32;
        let (rn, rm) = (reg(&mut rng), reg(&mut rng));
        let rd = if rng.below(2) == 0 { 31 } else { reg(&mut rng) };
        let setter = match rng.below(4) {
            0 => 0x7100_0000 | (sf << 31) | ((rng.below(2) as u32) << 22) | ((rng.below(4096) as u32) << 10) | (rn << 5) | rd,
            1 => 0x6b00_0000 | (sf << 31) | ((rng.below(3) as u32) << 22) | (rm << 16) | ((rng.below(if sf == 1 { 64 } else { 32 }) as u32) << 10) | (rn << 5) | rd,
            2 => 0x7200_0000 | (sf << 31) | ((rng.below(2) as u32 & sf) << 22) | ((rng.below(64) as u32) << 16) | ((rng.below(64) as u32) << 10) | (rn << 5) | 31,
            _ => 0x6a00_0000 | (sf << 31) | ((rng.below(4) as u32) << 22) | (rm << 16) | ((rng.below(if sf == 1 { 64 } else { 32 }) as u32) << 10) | (rn << 5) | 31,
        };
        if decode(setter) == Inst::Undefined {
            continue;
        }
        let bcond = 0x5400_0060 | (rng.below(14) as u32); // b.cond +12
        let marker = 0x9100_0400; // add x0, x0, #1
        let cmp = 0xeb03_005f; // cmp x2, x3 (writes the flags on both paths)
        let mut st = init_state(&mut rng);
        if rng.below(3) == 0 {
            st.x[rm as usize] = st.x[rn as usize];
        }
        tested += 1;
        // sometimes an independent (or not) instruction between the compare and the branch
        let mut words = vec![setter, bcond, marker, marker, cmp];
        if rng.below(2) == 0 {
            let (gd, gn) = (reg(&mut rng), reg(&mut rng));
            words.insert(1, 0x9100_0000 | ((rng.below(4096) as u32) << 10) | (gn << 5) | gd); // add xd, xn, #imm
        }
        if let Err(e) = check(&jit, &words, &st, &mut buf, 1, "fused") {
            fails.push(format!("{setter:08x} {bcond:08x}: {e}"));
            if fails.len() > 10 {
                break;
            }
        }
    }
    assert!(fails.is_empty(), "{} of {tested}:\n{}", fails.len(), fails.join("\n"));
}

#[test]
fn diff_flag_sequences() {
    let jit = Jit::new();
    let mut buf = vec![0u8; 64];
    let mut rng = Rng(99);
    let mut fails = Vec::new();
    let setters = [0xeb02_003fu32, 0x6b02_003f, 0xab02_003f, 0x2b02_003f, 0xea02_003f, 0x7100_043f, 0xba02_0020, 0xfa42_1824];
    for k in 0..4000 {
        let s = setters[k % setters.len()];
        let cond = rng.below(16) as u32;
        let csel = 0x9a82_0020 | (cond << 12) | ((rng.below(2) as u32) << 10) | ((rng.below(2) as u32) << 30); // csel/csinc/csinv/csneg x0, x1, x2
        let cset2 = 0x9a9f_07e3 | ((rng.below(16) as u32) << 12); // cset x3 (csinc x3, xzr, xzr, cond)
        let st = init_state(&mut rng);
        if let Err(e) = check(&jit, &[s, csel, cset2], &st, &mut buf, 1, "flags") {
            fails.push(e);
        }
    }
    assert!(fails.is_empty(), "{}", fails[..fails.len().min(10)].join("\n"));
}

/// LDXR/STXR pairs of all sizes, and LDAR/STLR.
#[test]
fn diff_exclusive() {
    let jit = Jit::new();
    let mut buf = vec![0u8; BUF];
    let bufmid = buf.as_mut_ptr() as u64 + BUF_MID as u64;
    let mut rng = Rng(5);
    let mut fails = Vec::new();
    for k in 0..400 {
        let size = (k % 4) as u32;
        let ldxr = 0x085f_7c41 | (size << 30) | ((rng.below(2) as u32) << 15); // ldxr/ldaxr x1, [x2]
        let add = 0x9100_0421; // add x1, x1, #1
        let stxr = 0x0803_7c41 | (size << 30) | ((rng.below(2) as u32) << 15); // stxr/stlxr w3, x1, [x2]
        let ldar = 0x08df_fc44 | (size << 30); // ldar x4, [x2]
        let stlr = 0x089f_fc41 | (size << 30); // stlr x1, [x2]
        let mut st = init_state(&mut rng);
        st.x[2] = bufmid + (rng.below(8) << 3);
        for snippet in [vec![ldxr, add, stxr], vec![ldar, stlr]] {
            if let Err(e) = check(&jit, &snippet, &st, &mut buf, k as u64, "excl") {
                fails.push(e);
            }
        }
    }
    assert!(fails.is_empty(), "{}", fails[..fails.len().min(10)].join("\n"));
}

#[test]
#[ignore]
fn probe_exclusive() {
    let jit = Jit::new();
    let mut buf = vec![0u8; BUF];
    let bufmid = buf.as_mut_ptr() as u64 + BUF_MID as u64;
    for (ld, stx) in [(0xc85f_7c41u32, 0xc803_7c41u32), (0xc85f_fc41, 0xc803_7c41), (0xc85f_fc41, 0xc803_fc41), (0xc85f_7c41, 0xc803_fc41)] {
        let (entry, _, _) = jit.load(&[ld, 0x9100_0421, stx]);
        let mut res = vec![];
        for _ in 0..8 {
            let mut rng = Rng(res.len() as u64 + 3);
            let mut st = init_state(&mut rng);
            st.x[2] = bufmid;
            if std::env::var_os("PROBE_SP").is_some() { st.sp = buf.as_ptr() as u64 + 1024; }
            jit.run_native(entry, &mut st);
            res.push(st.x[3]);
        }
        eprintln!("{ld:08x} {stx:08x}: {res:?}");
    }
}

/// Runs of 2-8 instructions (data processing, loads and stores, conditional branches over
/// one instruction) on a few registers, some kept in host registers and some in CpuState,
/// so that values pass between instructions through the translator's register cache.
#[test]
fn diff_sequences() {
    // x3 is the load/store base; x0, x1, x9, x20, x26 are mapped; x5-x8 live in CpuState;
    // 31 (XZR or SP) makes compares (fused with a following B.cond)
    const REGS: [u32; 10] = [0, 1, 5, 6, 7, 8, 9, 20, 26, 31];
    let jit = Jit::new();
    let mut buf = vec![0u8; BUF];
    let bufmid = buf.as_mut_ptr() as u64 + BUF_MID as u64;
    let seed = std::env::var("DIFF_SEED").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let iters = std::env::var("DIFF_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000);
    let mut rng = Rng((0x5e9 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)) | 1);
    let mut fails = Vec::new();
    let pick = |rng: &mut Rng| REGS[rng.below(REGS.len() as u64) as usize];
    for _ in 0..iters {
        let n = 2 + rng.below(7) as usize;
        let mut snippet = Vec::with_capacity(n + 1);
        while snippet.len() < n {
            let w = match rng.below(8) {
                // LDR/STR (64 or 32 bits) [x3, #imm]
                0 | 1 => {
                    let rt = pick(&mut rng);
                    let size = if rng.below(2) == 0 { 3 } else { 2 };
                    let imm = rng.below(8) as u32;
                    let load = rng.below(2) as u32;
                    (size << 30) | 0x3900_0000 | (load << 22) | (imm << 10) | (3 << 5) | rt
                }
                // B.cond / CBZ / CBNZ over the next instruction
                2 if snippet.len() + 1 < n => match rng.below(2) {
                    0 => 0x5400_0040 | rng.below(16) as u32,
                    _ => 0x3400_0040 | ((rng.below(2) as u32) << 31) | ((rng.below(2) as u32) << 24) | pick(&mut rng),
                },
                _ => {
                    let t = &DP[rng.below(DP.len() as u64) as usize];
                    let mut w = (rng.next() as u32 & !t.mask) | t.value;
                    for &lo in t.regs {
                        w = (w & !(31 << lo)) | (pick(&mut rng) << lo);
                    }
                    w
                }
            };
            if decode(w) == Inst::Undefined {
                continue;
            }
            snippet.push(w);
        }
        let mut st = init_state(&mut rng);
        set(&mut st, 3, bufmid + 8 * rng.below(8));
        let what = format!("seq {:08x?}", snippet);
        if let Err(e) = check(&jit, &snippet, &st, &mut buf, rng.next(), &what) {
            fails.push(e);
            if fails.len() > 10 {
                break;
            }
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}
