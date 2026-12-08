//! Sampling profiler (`A64RV_PROF=<file>`): SIGPROF every millisecond of the process's CPU
//! time records the interrupted host PC and return address. At exit the samples are
//! summarized into `<file>.<pid>`:
//!
//! ```text
//! T  <samples> <in translated code> <in the translator> <other>
//! G  <guest pc> <module>+<offset> <samples>     translated code, per guest instruction
//! B  <block pc> <module>+<offset> <insns> <samples>   per block
//! H  <host pc> <samples>                         in the translator (symbolize offline)
//! HC <host pc> <guest pc> <samples>               ... called from translated code (helpers)
//! HR <host pc> <return address> <samples>        ... with the return address register
//! ```
//!
//! `scripts/prof-report.py` symbolizes the host PCs with the translator's symbol table.
//! While profiling, a guest SIGPROF handler is recorded but never called.

use super::rt::shared;
use super::sys::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

pub const SIGPROF: u64 = 27;
const CAP: usize = 4 << 20;

pub static ON: AtomicBool = AtomicBool::new(false);
static BUF: AtomicU64 = AtomicU64::new(0);
static LEN: AtomicUsize = AtomicUsize::new(0);
static mut PATH: String = String::new();

extern "C" fn on_sigprof(_sig: i32, _info: *mut u8, uc: *mut u8) {
    let buf = BUF.load(Ordering::Relaxed) as *mut [u64; 2];
    let k = LEN.fetch_add(1, Ordering::Relaxed);
    if k < CAP && !buf.is_null() {
        unsafe {
            let pc = *(uc.add(176) as *const u64);
            let ra = *(uc.add(184) as *const u64);
            buf.add(k).write([pc, ra]);
        }
    }
}

pub fn init(path: String) {
    let r = mmap(0, (CAP * 16) as u64, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if is_err(r) {
        return;
    }
    BUF.store(r as u64, Ordering::Relaxed);
    unsafe { PATH = path };
    let act: [u64; 3] = [on_sigprof as extern "C" fn(i32, *mut u8, *mut u8) as usize as u64, 4 | 0x1000_0000 | 0x0800_0000, 0];
    unsafe {
        syscall6(nr::RT_SIGACTION, SIGPROF, act.as_ptr() as u64, 0, 8, 0, 0);
        // setitimer(ITIMER_PROF, {1 ms, 1 ms})
        let it: [u64; 4] = [0, 1000, 0, 1000];
        syscall6(103, 2, it.as_ptr() as u64, 0, 0, 0, 0);
    }
    ON.store(true, Ordering::Release);
}

/// Write the summary (at process exit).
pub fn dump() {
    if !ON.swap(false, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let it: [u64; 4] = [0; 4];
        syscall6(103, 2, it.as_ptr() as u64, 0, 0, 0, 0);
    }
    let n = LEN.load(Ordering::Acquire).min(CAP);
    let buf = unsafe { std::slice::from_raw_parts(BUF.load(Ordering::Relaxed) as *const [u64; 2], n) };
    let sh = shared();
    let (cs, ce) = sh.cfg.code_range;
    let (hs, he) = sh.cfg.host_image;
    let mut guest: HashMap<u64, u64> = HashMap::new();
    let mut blocks: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut host: HashMap<u64, u64> = HashMap::new();
    let mut hostc: HashMap<(u64, u64), u64> = HashMap::new();
    let mut hostr: HashMap<(u64, u64), u64> = HashMap::new();
    let (mut n_code, mut n_host, mut n_other) = (0u64, 0u64, 0u64);
    for &[pc, ra] in buf {
        if pc >= cs && pc < ce {
            n_code += 1;
            if let Some(h) = sh.index.guest_pc_of(pc) {
                *guest.entry(h.guest_pc).or_default() += 1;
                let b = blocks.entry(h.block_pc).or_insert((h.n_insns, 0));
                b.1 += 1;
            }
        } else if pc >= hs && pc < he {
            n_host += 1;
            *host.entry(pc).or_default() += 1;
            *hostr.entry((pc, ra)).or_default() += 1;
            if ra >= cs && ra < ce {
                let g = sh.index.guest_pc_of(ra).map(|x| x.guest_pc).unwrap_or(0);
                *hostc.entry((pc, g)).or_default() += 1;
            }
        } else {
            n_other += 1;
        }
    }
    let g = sh.lock();
    let modname = |pc: u64| -> String {
        match g.module_of(pc) {
            Some((m, off)) => {
                let p = &g.modules[m as usize].path;
                format!("{}+{off:#x}", p.rsplit('/').next().unwrap_or(p))
            }
            None => "?".into(),
        }
    };
    let mut out = format!("T {n} {n_code} {n_host} {n_other}\n");
    let mut v: Vec<_> = guest.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for (pc, c) in v.iter().take(3000) {
        out += &format!("G {pc:#x} {} {c}\n", modname(*pc));
    }
    let mut v: Vec<_> = blocks.into_iter().collect();
    v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    for (pc, (ni, c)) in v.iter().take(3000) {
        out += &format!("B {pc:#x} {} {ni} {c}\n", modname(*pc));
    }
    let mut v: Vec<_> = host.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for (pc, c) in v {
        out += &format!("H {pc:#x} {c}\n");
    }
    let mut v: Vec<_> = hostc.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for ((pc, gpc), c) in v.iter().take(5000) {
        out += &format!("HC {pc:#x} {gpc:#x} {c}\n");
    }
    let mut v: Vec<_> = hostr.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for ((pc, ra), c) in v.iter().take(3000) {
        out += &format!("HR {pc:#x} {ra:#x} {c}\n");
    }
    drop(g);
    let path = format!("{}.{}", unsafe { &*std::ptr::addr_of!(PATH) }, sh.pid.load(Ordering::Relaxed));
    let _ = std::fs::write(&path, out);
}
