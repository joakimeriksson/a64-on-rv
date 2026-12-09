//! Signals: guest handlers run with an arm64 signal frame.
//!
//! The host handler (`host_handler`) never runs guest code. For an asynchronous signal it
//! records the signal in the thread and sets `CpuState::interrupt`; translated code leaves at
//! its next chained branch (or the current block ends), and the dispatcher delivers the
//! signal between blocks. A synchronous signal (a fault in translated code) is mapped back to
//! the guest instruction through the block index; the host handler then abandons the block
//! (the thread continues in the entry trampoline's abandon path, back in the dispatcher) and the signal is
//! delivered with the faulting instruction's PC. A write to a translated, write-protected
//! code page is not a guest signal: the page's translations are dropped and the write goes
//! through.
//!
//! The frame is the Linux/arm64 `rt_sigframe`: siginfo, then a ucontext whose sigcontext
//! holds x0-x30, sp, pc, pstate and an fpsimd_context record (FPSR, FPCR, V0-V31), followed
//! by a frame record for the frame-pointer chain. The guest's signal mask is mirrored into
//! the host mask (except the fault signals, which the translator must always see), so the
//! kernel picks the thread for process-directed signals as it would natively.

use super::rt::{self, shared, Thread};
use super::sys::*;
use crate::state::exit;
use std::sync::atomic::{AtomicU64, Ordering};

pub const SIGILL: u64 = 4;
pub const SIGTRAP: u64 = 5;
pub const SIGBUS: u64 = 7;
pub const SIGFPE: u64 = 8;
pub const SIGKILL: u64 = 9;
pub const SIGSEGV: u64 = 11;
pub const SIGCHLD: u64 = 17;
pub const SIGCONT: u64 = 18;
pub const SIGSTOP: u64 = 19;
pub const SIGURG: u64 = 23;
pub const SIGWINCH: u64 = 28;

pub const SA_SIGINFO: u64 = 4;
pub const SA_RESTORER: u64 = 0x0400_0000;
pub const SA_ONSTACK: u64 = 0x0800_0000;
pub const SA_RESTART: u64 = 0x1000_0000;
pub const SA_NODEFER: u64 = 0x4000_0000;
pub const SA_RESETHAND: u64 = 0x8000_0000;

const SS_ONSTACK: u32 = 1;
const SS_DISABLE: u32 = 2;
const MINSIGSTKSZ: u64 = 5120; // arm64

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

pub fn bit(sig: u64) -> u64 {
    1u64 << (sig - 1)
}

/// Signals the translator always catches on the host (faults).
const FAULT_SIGS: u64 = (1 << (SIGILL - 1)) | (1 << (SIGTRAP - 1)) | (1 << (SIGBUS - 1)) | (1 << (SIGFPE - 1)) | (1 << (SIGSEGV - 1));
const UNBLOCKABLE: u64 = (1 << (SIGKILL - 1)) | (1 << (SIGSTOP - 1));

/// The guest's sigactions: handler, flags, mask, restorer (shared by all threads).
struct SigTable {
    handler: [AtomicU64; 65],
    flags: [AtomicU64; 65],
    mask: [AtomicU64; 65],
    restorer: [AtomicU64; 65],
}

static TABLE: SigTable = SigTable {
    handler: [const { AtomicU64::new(0) }; 65],
    flags: [const { AtomicU64::new(0) }; 65],
    mask: [const { AtomicU64::new(0) }; 65],
    restorer: [const { AtomicU64::new(0) }; 65],
};

fn host_sigaction(sig: u64, handler: u64, flags: u64, mask: u64) -> i64 {
    let act: [u64; 3] = [handler, flags, mask];
    unsafe { syscall6(nr::RT_SIGACTION, sig, act.as_ptr() as u64, 0, 8, 0, 0) }
}

fn handler_addr() -> u64 {
    host_handler as extern "C" fn(i32, *mut u8, *mut u8) as usize as u64
}

/// Signals ignored when the process started, recorded before Rust's runtime initialization
/// (which ignores SIGPIPE): the guest inherits those, not the translator's own settings.
static ORIG_IGNORED: AtomicU64 = AtomicU64::new(0);
static ORIG_RECORDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A64RV_FAULTLOG: report every synchronous fault handed to a guest handler (debugging).
static FAULTLOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn record_dispositions() {
    let mut mask = 0u64;
    for sig in 1..=64u64 {
        let mut old = [0u64; 3];
        let r = unsafe { syscall6(nr::RT_SIGACTION, sig, 0, old.as_mut_ptr() as u64, 8, 0, 0) };
        if r == 0 && old[0] == SIG_IGN {
            mask |= bit(sig);
        }
    }
    ORIG_IGNORED.store(mask, Ordering::Relaxed);
    ORIG_RECORDED.store(true, Ordering::Release);
}

// Runs from the C library's start-up code, before main and before Rust's runtime set-up.
#[used]
#[link_section = ".init_array"]
static RECORD_DISPOSITIONS: extern "C" fn() = record_dispositions;

/// Install the fault handlers and take over the dispositions the guest inherits: the
/// ones the process was started with. Rust's runtime ignores SIGPIPE; that is put back
/// (otherwise the guest, and every program it executes, would run with SIGPIPE ignored).
pub fn init() {
    FAULTLOG.store(std::env::var_os("A64RV_FAULTLOG").is_some(), Ordering::Relaxed);
    let orig = if ORIG_RECORDED.load(Ordering::Acquire) { ORIG_IGNORED.load(Ordering::Relaxed) } else { 0 };
    for sig in 1..=64u64 {
        let mut old = [0u64; 3];
        unsafe { syscall6(nr::RT_SIGACTION, sig, 0, old.as_mut_ptr() as u64, 8, 0, 0) };
        if orig & bit(sig) != 0 {
            TABLE.handler[sig as usize].store(SIG_IGN, Ordering::Relaxed);
        } else if old[0] == SIG_IGN && sig != SIGKILL && sig != SIGSTOP {
            host_sigaction(sig, SIG_DFL, 0, 0);
        }
    }
    for sig in [SIGILL, SIGTRAP, SIGBUS, SIGFPE, SIGSEGV] {
        host_sigaction(sig, handler_addr(), SA_SIGINFO | SA_ONSTACK, u64::MAX);
    }
}

/// Mirror the guest mask into the host mask (fault signals stay unblocked).
pub fn set_host_mask(mask: u64) {
    let m = mask & !FAULT_SIGS & !UNBLOCKABLE;
    unsafe { syscall6(135, 2 /* SIG_SETMASK */, &m as *const u64 as u64, 0, 8, 0, 0) };
}

pub fn read_fflags() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("frflags {0}", out(reg) v) };
    v
}
pub fn write_fflags(v: u64) {
    unsafe { core::arch::asm!("fsflags {0}", in(reg) v) };
}
pub fn write_frm_from_fpcr(fpcr: u64) {
    let rm = [0u64, 3, 2, 1][((fpcr >> 22) & 3) as usize];
    unsafe { core::arch::asm!("fsrm {0}", in(reg) rm) };
}
fn reverse5(v: u64) -> u64 {
    let mut r = 0;
    for k in 0..5 {
        r |= ((v >> k) & 1) << (4 - k);
    }
    r
}

/// rt_sigaction: the arm64 struct sigaction is {handler, flags, restorer, mask}.
pub fn sys_rt_sigaction(sig: u64, act: u64, old: u64) -> i64 {
    if !(1..=64).contains(&sig) {
        return -22;
    }
    if act != 0 && (sig == SIGKILL || sig == SIGSTOP) {
        return -22;
    }
    let k = sig as usize;
    let prev = [
        TABLE.handler[k].load(Ordering::Acquire),
        TABLE.flags[k].load(Ordering::Acquire),
        TABLE.restorer[k].load(Ordering::Acquire),
        TABLE.mask[k].load(Ordering::Acquire),
    ];
    if act != 0 {
        let g = unsafe { std::slice::from_raw_parts(act as *const u64, 4) };
        let (handler, flags, restorer, mask) = (g[0], g[1], g[2], g[3]);
        TABLE.flags[k].store(flags, Ordering::Release);
        TABLE.mask[k].store(mask, Ordering::Release);
        TABLE.restorer[k].store(restorer, Ordering::Release);
        TABLE.handler[k].store(handler, Ordering::Release);
        let profiling = sig == super::prof::SIGPROF && super::prof::ON.load(Ordering::Acquire);
        if FAULT_SIGS & bit(sig) == 0 && !profiling {
            if handler > SIG_IGN {
                host_sigaction(sig, handler_addr(), SA_SIGINFO | SA_ONSTACK, u64::MAX);
            } else {
                host_sigaction(sig, handler, flags & (SA_RESTART | 1 | 2), mask);
            }
        }
    }
    if old != 0 {
        unsafe { std::ptr::copy_nonoverlapping(prev.as_ptr(), old as *mut u64, 4) };
    }
    0
}

pub fn sys_rt_sigprocmask(th: &mut Thread, how: u64, set: u64, old: u64) -> i64 {
    let prev = th.sig.mask;
    if set != 0 {
        let s = unsafe { (set as *const u64).read_unaligned() };
        let new = match how {
            0 => prev | s,
            1 => prev & !s,
            2 => s,
            _ => return -22,
        } & !UNBLOCKABLE;
        th.sig.mask = new;
        set_host_mask(new);
        if th.sig.pending.load(Ordering::Acquire) & !new != 0 {
            th.st.interrupt = 1;
        }
    }
    if old != 0 {
        unsafe { (old as *mut u64).write_unaligned(prev) };
    }
    0
}

fn on_altstack(th: &Thread, sp: u64) -> bool {
    let (ss_sp, flags, size) = th.sig.alt;
    flags & SS_DISABLE == 0 && sp > ss_sp && sp <= ss_sp + size
}

pub fn sys_sigaltstack(th: &mut Thread, ss: u64, old: u64) -> i64 {
    let on = on_altstack(th, th.st.x[31]);
    let mut prev = [0u64; 3];
    prev[0] = th.sig.alt.0;
    prev[1] = (th.sig.alt.1 | if on { SS_ONSTACK } else { 0 }) as u64;
    prev[2] = th.sig.alt.2;
    if ss != 0 {
        if on {
            return -1; // EPERM
        }
        let n = unsafe { std::slice::from_raw_parts(ss as *const u64, 3) };
        let flags = n[1] as u32;
        if flags & !(SS_DISABLE | 0x8000_0000 /* SS_AUTODISARM */) != 0 {
            return -22;
        }
        if flags & SS_DISABLE != 0 {
            th.sig.alt = (0, SS_DISABLE, 0);
        } else {
            if n[2] < MINSIGSTKSZ {
                return -12;
            }
            th.sig.alt = (n[0], flags, n[2]);
        }
    }
    if old != 0 {
        unsafe { std::ptr::copy_nonoverlapping(prev.as_ptr(), old as *mut u64, 3) };
    }
    0
}

/// rt_sigsuspend: wait with a temporary mask; the handler of the signal that ends it runs
/// with that mask in effect and restores the old one.
pub fn sys_rt_sigsuspend(th: &mut Thread, set: u64) -> i64 {
    let s = unsafe { (set as *const u64).read_unaligned() } & !UNBLOCKABLE;
    let old = th.sig.mask;
    th.sig.mask = s;
    th.sig.restore_mask = Some(old);
    let hm = s & !FAULT_SIGS;
    loop {
        if deliverable(th) {
            break;
        }
        unsafe { syscall6(133, &hm as *const u64 as u64, 8, 0, 0, 0, 0) };
        if deliverable(th) {
            break;
        }
    }
    -4 // EINTR
}

pub fn sys_rt_sigpending(th: &Thread, set: u64) -> i64 {
    let mut host = 0u64;
    let r = unsafe { syscall6(136, &mut host as *mut u64 as u64, 8, 0, 0, 0, 0) };
    if r < 0 {
        return r;
    }
    let v = host | (th.sig.pending.load(Ordering::Acquire) & th.sig.mask);
    unsafe { (set as *mut u64).write_unaligned(v) };
    0
}

/// rt_sigtimedwait: a signal the host handler already took is returned from the thread's
/// pending set; otherwise the host call waits.
pub fn sys_rt_sigtimedwait(th: &mut Thread, a: &[u64; 6]) -> Option<i64> {
    let set = unsafe { (a[0] as *const u64).read_unaligned() };
    let p = th.sig.pending.load(Ordering::Acquire) & set;
    if p == 0 {
        return None;
    }
    let sig = p.trailing_zeros() as u64 + 1;
    th.sig.pending.fetch_and(!bit(sig), Ordering::AcqRel);
    if a[1] != 0 {
        let info = unsafe { (*th.sig.info.get())[sig as usize] };
        unsafe { std::ptr::copy_nonoverlapping(info.as_ptr(), a[1] as *mut u8, 128) };
    }
    Some(sig as i64)
}

pub fn deliverable(th: &Thread) -> bool {
    th.sig.sync_sig.get() != 0 || th.sig.pending.load(Ordering::Acquire) & !th.sig.mask != 0
}

/// Would the pending signal that ended a system call with EINTR ask for a restart?
pub fn restart_wanted(th: &Thread) -> bool {
    let p = th.sig.pending.load(Ordering::Acquire) & !th.sig.mask;
    if p == 0 {
        return false;
    }
    let sig = p.trailing_zeros() as usize + 1;
    let h = TABLE.handler[sig].load(Ordering::Acquire);
    h > SIG_IGN && TABLE.flags[sig].load(Ordering::Acquire) & SA_RESTART != 0
}

/// Terminate (or stop, or ignore) as the default action of `sig` would.
fn default_action(sig: u64) {
    if matches!(sig, SIGCHLD | SIGCONT | SIGURG | SIGWINCH) {
        return;
    }
    host_sigaction(sig, SIG_DFL, 0, 0);
    let m = 0u64;
    unsafe {
        syscall6(135, 2, &m as *const u64 as u64, 0, 8, 0, 0);
        syscall6(131, shared().pid.load(Ordering::Relaxed), rt::gettid(), sig, 0, 0, 0); // tgkill
    }
    if FAULT_SIGS & bit(sig) != 0 {
        exit_group(128 + sig as i32);
    }
}

/// Deliver one pending signal: build the arm64 frame and enter the guest handler.
pub fn deliver(th: &mut Thread) {
    let sync = th.sig.sync_sig.replace(0) as u64;
    let sig = if sync != 0 {
        sync
    } else {
        let p = th.sig.pending.load(Ordering::Acquire) & !th.sig.mask;
        if p == 0 {
            return;
        }
        let s = p.trailing_zeros() as u64 + 1;
        th.sig.pending.fetch_and(!bit(s), Ordering::AcqRel);
        s
    };
    let k = sig as usize;
    let handler = TABLE.handler[k].load(Ordering::Acquire);
    let flags = TABLE.flags[k].load(Ordering::Acquire);
    let amask = TABLE.mask[k].load(Ordering::Acquire);
    let restorer = TABLE.restorer[k].load(Ordering::Acquire);
    if handler == SIG_IGN && sync == 0 {
        return;
    }
    if handler <= SIG_IGN {
        default_action(sig);
        return;
    }
    let info: [u8; 128] = unsafe { (*th.sig.info.get())[k] };
    let st = &mut th.st;

    // Stack: the alternate stack if asked for and not already on it.
    let use_alt = flags & SA_ONSTACK != 0 && th.sig.alt.1 & SS_DISABLE == 0 && !{
        let (ss_sp, fl, size) = th.sig.alt;
        fl & SS_DISABLE == 0 && st.x[31] > ss_sp && st.x[31] <= ss_sp + size
    };
    let top = if use_alt { th.sig.alt.0 + th.sig.alt.2 } else { st.x[31] };
    const UC: u64 = 128; // ucontext offset in the frame
    const MC: u64 = UC + 176; // sigcontext
    const FRAME: u64 = UC + 176 + 4384; // sizeof(struct rt_sigframe)
    let record = (top - 16) & !15;
    let frame = (record - FRAME) & !15;
    let old_mask = th.sig.restore_mask.take().unwrap_or(th.sig.mask);
    unsafe {
        std::ptr::write_bytes(frame as *mut u8, 0, (record + 16 - frame) as usize);
        std::ptr::copy_nonoverlapping(info.as_ptr(), frame as *mut u8, 128);
        let w64 = |off: u64, v: u64| ((frame + off) as *mut u64).write(v);
        let w32 = |off: u64, v: u32| ((frame + off) as *mut u32).write(v);
        // uc_stack, uc_sigmask
        w64(UC + 16, th.sig.alt.0);
        w32(UC + 24, th.sig.alt.1 | if use_alt { SS_ONSTACK } else { 0 });
        w64(UC + 32, th.sig.alt.2);
        w64(UC + 40, old_mask);
        // sigcontext
        let fault_addr = if sync != 0 { u64::from_le_bytes(info[16..24].try_into().unwrap()) } else { 0 };
        w64(MC, fault_addr);
        for r in 0..31 {
            w64(MC + 8 + 8 * r, st.x[r as usize]);
        }
        w64(MC + 256, st.x[31]);
        w64(MC + 264, st.pc);
        w64(MC + 272, st.nzcv());
        // fpsimd_context
        let fp = MC + 288;
        w32(fp, 0x4650_8001);
        w32(fp + 4, 528);
        w32(fp + 8, (reverse5(read_fflags()) | st.fpsr) as u32);
        w32(fp + 12, st.fpcr as u32);
        for q in 0..32 {
            w64(fp + 16 + 16 * q, st.vreg[q as usize][0]);
            w64(fp + 24 + 16 * q, st.vreg[q as usize][1]);
        }
        // terminator record is already zero; frame record
        (record as *mut u64).write(st.x[29]);
        ((record + 8) as *mut u64).write(st.x[30]);
    }
    st.x[0] = sig;
    st.x[1] = frame;
    st.x[2] = frame + UC;
    st.x[29] = record;
    st.x[30] = if flags & SA_RESTORER != 0 && restorer != 0 { restorer } else { shared().cfg.sigtramp };
    st.x[31] = frame;
    st.pc = handler;
    let mut m = th.sig.mask | amask;
    if flags & SA_NODEFER == 0 {
        m |= bit(sig);
    }
    th.sig.mask = m & !UNBLOCKABLE;
    set_host_mask(th.sig.mask);
    if flags & SA_RESETHAND != 0 {
        TABLE.handler[k].store(SIG_DFL, Ordering::Release);
        if FAULT_SIGS & bit(sig) == 0 {
            host_sigaction(sig, SIG_DFL, 0, 0);
        }
    }
    if shared().cfg.strace {
        crate::rtlog!("[a64rv] signal {sig} delivered to handler {handler:#x} (frame {frame:#x})");
    }
}

/// rt_sigreturn: restore the state saved in the frame at the guest SP.
pub fn sys_rt_sigreturn(th: &mut Thread) {
    let frame = th.st.x[31];
    const UC: u64 = 128;
    const MC: u64 = UC + 176;
    let r64 = |off: u64| unsafe { ((frame + off) as *const u64).read() };
    let r32 = |off: u64| unsafe { ((frame + off) as *const u32).read() };
    let st = &mut th.st;
    for r in 0..31 {
        st.x[r as usize] = r64(MC + 8 + 8 * r);
    }
    st.x[31] = r64(MC + 256);
    st.pc = r64(MC + 264);
    st.set_nzcv(r64(MC + 272));
    let mut off = MC + 288;
    while off < MC + 288 + 4096 - 8 {
        let (magic, size) = (r32(off), r32(off + 4) as u64);
        if magic == 0 || size < 8 {
            break;
        }
        if magic == 0x4650_8001 {
            let fpsr = r32(off + 8) as u64;
            st.fpcr = r32(off + 12) as u64;
            st.fpsr = fpsr & !0x9f;
            write_fflags(reverse5(fpsr & 0x1f));
            write_frm_from_fpcr(st.fpcr);
            for q in 0..32 {
                st.vreg[q as usize] = [r64(off + 16 + 16 * q), r64(off + 24 + 16 * q)];
            }
        }
        off += size;
    }
    let mask = r64(UC + 40) & !UNBLOCKABLE;
    th.sig.mask = mask;
    set_host_mask(mask);
    let (ss_sp, ss_flags, ss_size) = (r64(UC + 16), r32(UC + 24) & !SS_ONSTACK, r64(UC + 32));
    if ss_flags & SS_DISABLE != 0 {
        th.sig.alt = (0, SS_DISABLE, 0);
    } else if ss_size >= MINSIGSTKSZ {
        th.sig.alt = (ss_sp, ss_flags, ss_size);
    }
}

/// The host handler for every signal the guest handles, and for the fault signals.
extern "C" fn host_handler(sig: i32, info: *mut u8, uc: *mut u8) {
    let sig = sig as u64;
    let code = unsafe { *(info.add(8) as *const i32) };
    let addr = unsafe { *(info.add(16) as *const u64) };
    let th = rt::current();
    let synchronous = FAULT_SIGS & bit(sig) != 0 && code > 0;
    if synchronous {
        // A guest write to a translated code page we write-protected (SEGV_ACCERR).
        if sig == SIGSEGV && code == 2 {
            let sh = shared();
            if !sh.held_by_me() {
                let mut g = sh.lock();
                if g.unprotect(addr & !(rt::PAGE - 1)) {
                    return;
                }
            }
        }
        if th.is_null() {
            report_fault(sig, addr, uc, None);
        }
        let th = unsafe { &mut *th };
        if !th.in_guest.load(Ordering::Acquire) {
            report_fault(sig, addr, uc, None);
        }
        let hpc = unsafe { *(uc.add(176) as *const u64) };
        let gpc = shared().index.guest_pc_of(hpc).map(|x| x.guest_pc).unwrap_or(th.st.pc);
        let k = sig as usize;
        let handler = TABLE.handler[k].load(Ordering::Acquire);
        if handler > SIG_IGN && th.sig.mask & bit(sig) == 0 {
            if FAULTLOG.load(Ordering::Relaxed) {
                log_fault(sig, code, addr, hpc, gpc);
            }
            unsafe {
                std::ptr::copy_nonoverlapping(info, (*th.sig.info.get())[k].as_mut_ptr(), 128);
                th.st.pc = gpc;
                th.sig.sync_sig.set(sig as u32);
                // continue in the trampoline's abandon path: back to the dispatcher with
                // exit::SIGNAL. In translated code the mapped guest registers and flags are
                // in the host registers (stored on the way out); in a helper CpuState is
                // already complete.
                let in_code = hpc >= shared().cfg.code_range.0 && hpc < shared().cfg.code_range.1;
                let target = if in_code { &super::cache::ABANDON_SAVE } else { &super::cache::ABANDON_NOSAVE };
                *(uc.add(176) as *mut u64) = target.load(Ordering::Relaxed);
                *(uc.add(176 + 8 * 10) as *mut u64) = exit::SIGNAL;
                *(uc.add(176 + 8 * 11) as *mut u64) = th.st.host_sp;
            }
            return;
        }
        th.st.pc = gpc;
        report_fault(sig, addr, uc, Some(gpc));
    }
    if th.is_null() {
        return;
    }
    let th = unsafe { &mut *th };
    unsafe { std::ptr::copy_nonoverlapping(info, (*th.sig.info.get())[sig as usize].as_mut_ptr(), 128) };
    th.sig.pending.fetch_or(bit(sig), Ordering::AcqRel);
    unsafe { std::ptr::write_volatile(&mut th.st.interrupt, 1) };
    // About to enter a system call (past its pending check): make it return EINTR instead.
    let pc = unsafe { *(uc.add(176) as *const u64) };
    if pc >= a64rv_safe_start as *const () as u64 && pc < a64rv_safe_end as *const () as u64 {
        unsafe { *(uc.add(176) as *mut u64) = a64rv_safe_intr as *const () as u64 };
    }
}

/// A64RV_FAULTLOG: one line per fault handed to the guest (no allocation).
fn log_fault(sig: u64, code: i32, addr: u64, hpc: u64, gpc: u64) {
    let mut b = [0u8; 18];
    eprint_raw("a64rv: fault sig ");
    eprint_raw(fmt_hex(sig, &mut b));
    eprint_raw(" code ");
    eprint_raw(fmt_hex(code as u64, &mut b));
    eprint_raw(" tid ");
    eprint_raw(fmt_hex(rt::gettid(), &mut b));
    eprint_raw(" guest pc ");
    eprint_raw(fmt_hex(gpc, &mut b));
    eprint_raw(" addr ");
    eprint_raw(fmt_hex(addr, &mut b));
    eprint_raw(" host pc ");
    eprint_raw(fmt_hex(hpc, &mut b));
    let cr = shared().cfg.code_range;
    if hpc >= cr.0 && hpc < cr.1 {
        eprint_raw(" (code cache)");
    } else {
        eprint_raw(" (translator +");
        eprint_raw(fmt_hex(hpc.wrapping_sub(shared().cfg.host_image.0), &mut b));
        eprint_raw(")");
    }
    eprint_raw(" insn ");
    eprint_raw(fmt_hex(unsafe { (gpc as *const u32).read_volatile() } as u64, &mut b));
    let sh = shared();
    if !sh.held_by_me() {
        let g = sh.lock();
        if let Some((m, off)) = g.module_of(gpc) {
            eprint_raw(" ");
            eprint_raw(&g.modules[m as usize].path);
            eprint_raw("+");
            eprint_raw(fmt_hex(off, &mut b));
        }
    }
    eprint_raw("\n");
}

/// A fault the guest does not handle (or a fault in the translator): report and exit as the
/// signal would.
fn report_fault(sig: u64, addr: u64, uc: *mut u8, gpc: Option<u64>) -> ! {
    let hpc = unsafe { *(uc.add(176) as *const u64) };
    let mut b1 = [0u8; 18];
    let mut b2 = [0u8; 18];
    let name = match sig {
        11 => "SIGSEGV",
        7 => "SIGBUS",
        4 => "SIGILL",
        8 => "SIGFPE",
        5 => "SIGTRAP",
        _ => "signal",
    };
    match gpc {
        Some(gpc) => {
            eprint_raw("a64rv: guest ");
            eprint_raw(name);
            eprint_raw(" at guest pc ");
            eprint_raw(fmt_hex(gpc, &mut b1));
            eprint_raw(", fault address ");
            eprint_raw(fmt_hex(addr, &mut b2));
            let insn = unsafe { (gpc as *const u32).read() };
            eprint_raw(&format!(" (instruction {insn:08x}: {:?})\n", crate::a64::decode::decode(insn)));
        }
        None => {
            eprint_raw("a64rv: internal error: ");
            eprint_raw(name);
            eprint_raw(" in the translator at host pc ");
            eprint_raw(fmt_hex(hpc, &mut b1));
            eprint_raw(", fault address ");
            eprint_raw(fmt_hex(addr, &mut b2));
            let th = rt::current();
            if !th.is_null() {
                eprint_raw(", last guest pc ");
                eprint_raw(fmt_hex(unsafe { (*th).st.pc }, &mut b1));
            }
            eprint_raw("\n");
        }
    }
    exit_group(128 + sig as i32);
}

/// End the process as signal `sig` with its default action would (seccomp kills).
pub fn die_by(sig: u64) -> ! {
    host_sigaction(sig, SIG_DFL, 0, 0);
    let m = !bit(sig);
    let mut set = !0u64;
    set &= m;
    unsafe {
        syscall6(135, 2, &set as *const u64 as u64, 0, 8, 0, 0); // only sig unblocked
        syscall6(131, shared().pid.load(Ordering::Relaxed), super::rt::gettid(), sig, 0, 0, 0); // tgkill
    }
    exit_group(128 + sig as i32);
}

pub fn has_handler(sig: u64) -> bool {
    TABLE.handler[sig as usize].load(Ordering::Acquire) > SIG_IGN
}

/// Raise a synchronous signal from the dispatcher (UDF/undefined instruction, BRK): the
/// thread's PC is the instruction.
pub fn raise_sync(th: &mut Thread, sig: u64, code: i32, addr: u64) {
    let mut info = [0u8; 128];
    info[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
    info[8..12].copy_from_slice(&code.to_le_bytes());
    info[16..24].copy_from_slice(&addr.to_le_bytes());
    unsafe { (*th.sig.info.get())[sig as usize] = info };
    th.sig.sync_sig.set(sig as u32);
}
