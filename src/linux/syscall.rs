//! Guest system calls.
//!
//! AArch64 and RISC-V 64 Linux both use the asm-generic system call table, so a guest system
//! call is passed to the host with the same number and arguments unless it is one of the
//! differences handled here:
//!
//! - `brk` is emulated: the host break belongs to the translator's own allocator.
//! - open flags: arm64 has its own values for O_DIRECTORY, O_NOFOLLOW, O_DIRECT and
//!   O_LARGEFILE (asm/fcntl.h); they are converted for openat, openat2 and fcntl F_GETFL/F_SETFL.
//! - `renameat` (38) exists on arm64 only; it becomes renameat2 with flags 0.
//! - `clone`: arm64 has CLONE_BACKWARDS argument order (tls before child_tid); CLONE_SETTLS
//!   sets the guest TPIDR_EL0, never the host thread pointer; a new stack becomes the guest SP.
//!   Threads (CLONE_VM) get a host thread each (`spawn_thread`); forks go through the C
//!   library's fork() with the translator's locks held (`fork_process`), so that the child
//!   inherits no lock held by a thread it does not have; vfork-style clones run as a fork
//!   whose parent waits until the child has executed a program or exited.
//! - signals (`rt_sigaction`, `rt_sigprocmask`, `sigaltstack`, `rt_sigsuspend`,
//!   `rt_sigreturn`, ...) are emulated in `signal.rs`; arm64's struct sigaction has
//!   sa_restorer, riscv64's does not.
//! - `execve`/`execveat` of an AArch64 ELF runs it under this translator again, keeping argv[0].
//! - `uname` reports machine "aarch64"; readlink of /proc/self/exe gives the guest program
//!   (or its launcher), opening or stat'ing it gives the guest program.
//! - `mmap`/`mprotect`: the arm64-only PROT_BTI/PROT_MTE bits are dropped; executable guest
//!   mappings are tracked (they are where the translator may fetch code) and are mapped
//!   without host execute permission.
//! - `rseq` returns ENOSYS (its abort handler would be guest code the kernel cannot run), as
//!   do the architecture-specific numbers 244..=259 (riscv_hwprobe, riscv_flush_icache).
//! - prctl options specific to arm64 (SVE, PAC, tagged addresses, SME) or riscv (vector)
//!   return EINVAL.

use super::sys::{self, nr, syscall6};
use super::rt::{shared, Thread};
use super::signal;
use std::sync::atomic::Ordering;

const ENOSYS: i64 = -38;
const EINVAL: i64 = -22;
const EFAULT: i64 = -14;

use crate::abi::{open_flags_to_guest, open_flags_to_host};

const CLONE_VM: u64 = 0x100;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_SETTLS: u64 = 0x80000;

const PROT_ARM64_BTI: u64 = 0x10;
const PROT_ARM64_MTE: u64 = 0x20;

/// /proc/self/exe or /proc/<our pid>/exe
fn is_self_exe(p: &str) -> bool {
    p == "/proc/self/exe" || p == "/proc/thread-self/exe" || p == format!("/proc/{}/exe", shared().pid.load(Ordering::Relaxed))
}

fn cbytes_at(p: u64) -> Vec<u8> {
    let mut v = Vec::new();
    if p == 0 {
        return v;
    }
    let mut a = p as *const u8;
    unsafe {
        while *a != 0 {
            v.push(*a);
            a = a.add(1);
        }
    }
    v
}

fn cstr_at(p: u64) -> Option<String> {
    if p == 0 {
        return None;
    }
    let mut v = Vec::new();
    let mut a = p as *const u8;
    unsafe {
        while *a != 0 {
            v.push(*a);
            a = a.add(1);
        }
    }
    Some(String::from_utf8_lossy(&v).into_owned())
}

/// Pass a system call to the host; it does not start when a deliverable signal is pending
/// (see `sys::safe_syscall`).
fn host(nr: u64, a: &[u64; 6]) -> i64 {
    let th = super::rt::current();
    if th.is_null() {
        return unsafe { syscall6(nr, a[0], a[1], a[2], a[3], a[4], a[5]) };
    }
    let th = unsafe { &*th };
    let c = sys::SafeCall { pending: th.sig.pending.as_ptr(), mask: th.sig.mask, nr, args: *a };
    unsafe { sys::safe_syscall(&c) }
}

/// Handle the SVC the thread stopped at. `st.pc` is the instruction after the SVC.
pub fn handle(th: &mut Thread) {
    let sh = shared();
    sh.n_syscalls.fetch_add(1, Ordering::Relaxed);
    let st = &th.st;
    let nr = st.x[8];
    let a = [st.x[0], st.x[1], st.x[2], st.x[3], st.x[4], st.x[5]];
    if super::seccomp::active() {
        use super::seccomp::Verdict;
        match super::seccomp::verdict(nr, st.pc, &a) {
            Verdict::Allow => {}
            Verdict::Errno(e) => {
                th.st.x[0] = (-e) as u64;
                return;
            }
            Verdict::Trap(data) => {
                // SIGSYS, SYS_SECCOMP: the call is not made
                let mut info = [0u8; 128];
                info[0..4].copy_from_slice(&31i32.to_le_bytes());
                info[4..8].copy_from_slice(&(data as i32).to_le_bytes());
                info[8..12].copy_from_slice(&1i32.to_le_bytes());
                info[16..24].copy_from_slice(&th.st.pc.to_le_bytes());
                info[24..28].copy_from_slice(&(nr as i32).to_le_bytes());
                info[28..32].copy_from_slice(&super::seccomp::AUDIT_ARCH_AARCH64.to_le_bytes());
                unsafe { (*th.sig.info.get())[31] = info };
                th.sig.sync_sig.set(31);
                return;
            }
            Verdict::KillThread if sh.n_threads.load(Ordering::Acquire) > 1 => {
                sh.n_threads.fetch_sub(1, Ordering::AcqRel);
                unsafe { syscall6(nr::EXIT, 0, 0, 0, 0, 0, 0) };
            }
            Verdict::KillThread | Verdict::KillProcess => signal::die_by(31),
            Verdict::Kill9 => signal::die_by(9),
        }
    }
    if nr == 139 {
        // rt_sigreturn: every register comes from the frame (x0 included)
        signal::sys_rt_sigreturn(th);
        if sh.cfg.strace {
            crate::rtlog!("[a64rv] rt_sigreturn() -> pc {:#x}", th.st.pc);
        }
        return;
    }
    let mut ret = dispatch(th, nr, &a);
    // A write into a write-protected translated page fails with EFAULT in the kernel:
    // unprotect (and drop translations) and try once more.
    if ret == EFAULT && nr != nr::EXIT && nr != nr::EXIT_GROUP {
        let again = { sh.lock().unprotect_all() };
        if again {
            ret = dispatch(th, nr, &a);
        }
    }
    if sh.cfg.strace {
        let n = name(nr);
        if n == "syscall" {
            crate::rtlog!("[a64rv] {} syscall_{nr}({:#x}, {:#x}, {:#x}, {:#x}) = {}", th.tid, a[0], a[1], a[2], a[3], ret);
        } else {
            crate::rtlog!("[a64rv] {} {n}({:#x}, {:#x}, {:#x}, {:#x}) = {}", th.tid, a[0], a[1], a[2], a[3], ret);
        }
    }
    // Interrupted by a signal whose handler asked for SA_RESTART: run the SVC again after
    // the handler (the kernel's ERESTARTSYS), unless the call is one that never restarts.
    if ret == -4 && !matches!(nr, 101 | 115 | 73 | 72 | 22 | 133 | 137) && signal::restart_wanted(th) {
        th.st.pc -= 4;
        th.st.x[0] = a[0];
        return;
    }
    th.st.x[0] = ret as u64;
}

/// Which argument of a path-taking system call is a path that may be redirected into the
/// sysroot (read-only lookups only).
fn path_arg(nr: u64, a: &[u64; 6]) -> Option<usize> {
    match nr {
        nr::OPENAT if a[2] & 0o103 == 0 => Some(1), // not O_WRONLY/O_RDWR/O_CREAT
        79 | 48 | 439 | nr::READLINKAT | 291 => Some(1), // newfstatat faccessat faccessat2 readlinkat statx
        8 | 9 | 11 | 12 | 43 => Some(0),             // getxattr lgetxattr listxattr llistxattr statfs
        _ => None,
    }
}

/// The host path to use for a guest path: absolute library paths (/lib, /usr/lib, the ld.so
/// cache and preload files) are looked up in the sysroot first, like qemu-user's -L; other
/// absolute paths of shared libraries (`*.so`, `*.so.*`) when the root has an AArch64 file
/// there and the host has none.
pub fn redirect(path: &str) -> Option<String> {
    if is_self_exe(path) {
        // the guest's own executable is the AArch64 program, not the translator
        return Some(shared().cfg.exe_path.clone());
    }
    let root = shared().cfg.sysroot.as_ref()?;
    let lib = ["/lib/", "/lib64/", "/usr/lib/", "/etc/ld.so.cache", "/etc/ld.so.preload"];
    if lib.iter().any(|p| path.starts_with(p)) {
        let cand = format!("{root}{path}");
        return if std::fs::symlink_metadata(&cand).is_ok() { Some(cand) } else { None };
    }
    // Other absolute paths of shared libraries (LD_PRELOAD, dlopen): the root's copy when
    // the host has no AArch64 library there.
    let base = path.rsplit('/').next().unwrap_or("");
    if path.starts_with('/') && (base.ends_with(".so") || base.contains(".so.")) {
        let cand = format!("{root}{path}");
        if is_a64_elf(&cand) && !is_a64_elf(path) {
            return Some(cand);
        }
    }
    None
}

fn overlaps_host(addr: u64, len: u64) -> bool {
    let cfg = &shared().cfg;
    let end = addr.saturating_add(len);
    let (cs, ce) = cfg.code_range;
    let (is, ie) = cfg.host_image;
    (addr < ce && end > cs) || (addr < ie && end > is)
}

fn dispatch(th: &mut Thread, nr: u64, a: &[u64; 6]) -> i64 {
    let sh = shared();
    let redirected;
    let mut a = *a;
    if let Some(k) = path_arg(nr, &a) {
        if let Some(p) = cstr_at(a[k]) {
            if !(nr == nr::READLINKAT && is_self_exe(&p)) {
                if let Some(np) = redirect(&p) {
                    if sh.cfg.strace {
                        crate::rtlog!("[a64rv] path {p} -> {np}");
                    }
                    redirected = format!("{np}\0");
                    a[k] = redirected.as_ptr() as u64;
                }
            }
        }
    }
    let a = &a;
    match nr {
        nr::EXIT => {
            if sh.cfg.strace {
                crate::rtlog!("[a64rv] {} exit({})", th.tid, a[0] as i32);
            }
            // The last thread's exit ends the process: print the statistics first.
            if sh.n_threads.fetch_sub(1, Ordering::AcqRel) == 1 {
                sh.lock().persist(true);
                if sh.cfg.stats {
                    super::print_stats();
                }
                super::prof::dump();
            }
            // (the host thread's own stack and bookkeeping are not reclaimed)
            unsafe { syscall6(nr::EXIT, a[0], 0, 0, 0, 0, 0) };
            unreachable!()
        }
        nr::EXIT_GROUP => {
            if sh.cfg.strace {
                crate::rtlog!("[a64rv] {} exit_group({})", th.tid, a[0] as i32);
            }
            sh.lock().persist(true);
            if sh.cfg.stats {
                super::print_stats();
            }
            super::prof::dump();
            unsafe { syscall6(nr::EXIT_GROUP, a[0], 0, 0, 0, 0, 0) };
            unreachable!()
        }
        nr::BRK => sh.lock().brk(a[0]) as i64,
        nr::MMAP => {
            let prot = a[2] & !(PROT_ARM64_BTI | PROT_ARM64_MTE);
            if a[3] & (sys::MAP_FIXED | sys::MAP_FIXED_NOREPLACE) != 0 && overlaps_host(a[0], a[1]) {
                return -12; // ENOMEM: would clobber the translator
            }
            let mut g = sh.lock();
            let r = sys::mmap(a[0], a[1], prot & !sys::PROT_EXEC, a[3], a[4] as i64, a[5]);
            if !sys::is_err(r) {
                g.forget(r as u64, a[1]);
                if prot & sys::PROT_EXEC != 0 {
                    g.add_exec(r as u64, a[1], prot & sys::PROT_WRITE != 0);
                    if a[3] & sys::MAP_ANONYMOUS == 0 {
                        let fdpath = format!("/proc/self/fd/{}", a[4] as i32);
                        let path = std::fs::read_link(&fdpath).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| format!("fd {}", a[4] as i32));
                        let cacheable = prot & sys::PROT_WRITE == 0 && a[3] & 0x0f == sys::MAP_PRIVATE;
                        g.add_module(path, r as u64, r as u64 + a[1], a[5], if cacheable { Some(fdpath.as_str()) } else { None });
                    }
                }
            }
            r
        }
        nr::MPROTECT => {
            let prot = a[2] & !(PROT_ARM64_BTI | PROT_ARM64_MTE);
            let mut g = sh.lock();
            let r = sys::mprotect(a[0], a[1], prot & !sys::PROT_EXEC);
            if r == 0 {
                let exec = prot & sys::PROT_EXEC != 0;
                let write = prot & sys::PROT_WRITE != 0;
                if exec && !write && g.all_exec(a[0], a[1]) {
                    // still the same code, now read-only: translations stay valid
                    g.protected.retain(|&p| p < a[0] || p >= a[0] + a[1]);
                    g.smc_open.retain(|&p| p < a[0] || p >= a[0] + a[1]);
                } else {
                    g.forget(a[0], a[1]);
                    if exec {
                        g.add_exec(a[0], a[1], write);
                    }
                }
            }
            r
        }
        nr::MUNMAP => {
            if overlaps_host(a[0], a[1]) {
                return EINVAL;
            }
            let mut g = sh.lock();
            let r = sys::munmap(a[0], a[1]);
            if r == 0 {
                g.forget(a[0], a[1]);
            }
            r
        }
        nr::MREMAP => {
            let mut g = sh.lock();
            let r = host(nr, a);
            if !sys::is_err(r) {
                g.forget(a[0], a[1]);
            }
            r
        }
        nr::OPENAT => host(nr, &[a[0], a[1], open_flags_to_host(a[2]), a[3], 0, 0]),
        437 => {
            // openat2(dirfd, path, struct open_how *how, size)
            if a[2] == 0 || a[3] < 8 {
                return host(nr, a);
            }
            let mut how = vec![0u8; a[3] as usize];
            unsafe { std::ptr::copy_nonoverlapping(a[2] as *const u8, how.as_mut_ptr(), how.len()) };
            let f = u64::from_le_bytes(how[0..8].try_into().unwrap());
            how[0..8].copy_from_slice(&open_flags_to_host(f).to_le_bytes());
            host(nr, &[a[0], a[1], how.as_ptr() as u64, a[3], 0, 0])
        }
        nr::FCNTL => match a[1] {
            3 => {
                // F_GETFL
                let r = host(nr, a);
                if r < 0 {
                    r
                } else {
                    open_flags_to_guest(r as u64) as i64
                }
            }
            4 => host(nr, &[a[0], a[1], open_flags_to_host(a[2]), 0, 0, 0]), // F_SETFL
            _ => host(nr, a),
        },
        38 => host(nr::RENAMEAT2, &[a[0], a[1], a[2], a[3], 0, 0]),
        nr::UNAME => {
            let r = host(nr, a);
            if r == 0 && a[0] != 0 {
                let machine = (a[0] + 4 * 65) as *mut u8;
                let m = b"aarch64\0";
                unsafe { std::ptr::copy_nonoverlapping(m.as_ptr(), machine, m.len()) };
            }
            r
        }
        nr::READLINKAT => {
            if let Some(p) = cstr_at(a[1]) {
                if is_self_exe(&p) {
                    let b = sh.cfg.self_path.as_bytes();
                    let n = b.len().min(a[3] as usize);
                    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), a[2] as *mut u8, n) };
                    return n as i64;
                }
            }
            host(nr, a)
        }
        nr::RT_SIGACTION => signal::sys_rt_sigaction(a[0], a[1], a[2]),
        135 => signal::sys_rt_sigprocmask(th, a[0], a[1], a[2]),
        132 => signal::sys_sigaltstack(th, a[0], a[1]),
        133 => signal::sys_rt_sigsuspend(th, a[0]),
        136 => signal::sys_rt_sigpending(th, a[0]),
        137 => match signal::sys_rt_sigtimedwait(th, a) {
            Some(r) => r,
            None => host(nr, a),
        },
        nr::CLONE => clone(th, a),
        435 => ENOSYS, // clone3: callers fall back to clone
        nr::EXECVE => execve(a, AT_FDCWD_U, 0),
        277 => super::seccomp::sys_seccomp(a[0], a[1], a[2]),
        281 => execve(&[a[1], a[2], a[3], 0, 0, 0], a[0], a[4]), // execveat(dirfd, path, argv, envp, flags)
        293 => ENOSYS, // rseq
        244..=259 => ENOSYS,
        167 if a[0] == 21 || a[0] == 22 => super::seccomp::prctl(a[0], a[1], a[2]),
        167 => match a[0] {
            // prctl: arm64 SVE/PAC/tagged-address/SME controls, riscv vector controls
            50..=56 | 60..=64 | 69 | 70 => EINVAL,
            _ => host(nr, a),
        },
        _ => host(nr, a),
    }
}

pub const CLONE_PARENT_SETTID: u64 = 0x100000;
pub const CLONE_CHILD_CLEARTID: u64 = 0x200000;
pub const CLONE_CHILD_SETTID: u64 = 0x1000000;

fn clone(th: &mut Thread, a: &[u64; 6]) -> i64 {
    // arm64 (CLONE_BACKWARDS): clone(flags, stack, parent_tid, tls, child_tid)
    // riscv64:                 clone(flags, stack, parent_tid, child_tid, tls)
    let (mut flags, stack, ptid, tls, ctid) = (a[0], a[1], a[2], a[3], a[4]);
    if flags & CLONE_VM != 0 && flags & CLONE_VFORK == 0 {
        return super::spawn_thread(th, flags, stack, ptid, tls, ctid);
    }
    if flags & CLONE_VM != 0 {
        // vfork: run as a fork (the child gets its own copy of the translator).
        flags &= !CLONE_VM;
    }
    let vfork = flags & CLONE_VFORK != 0;
    let settls = flags & CLONE_SETTLS != 0;
    flags &= !(CLONE_SETTLS | CLONE_VFORK);
    // vfork: the parent waits until the child has executed a program or exited, as with a
    // real vfork; the child holds the write end of a close-on-exec pipe until then.
    let mut vpipe = [-1i32; 2];
    if vfork {
        // pipe2(O_CLOEXEC), moved out of the guest's usual descriptor range
        if unsafe { syscall6(59, vpipe.as_mut_ptr() as u64, 0o2000000, 0, 0, 0, 0) } == 0 {
            for fd in vpipe.iter_mut() {
                let hi = unsafe { syscall6(nr::FCNTL, *fd as u64, 1030, 920, 0, 0, 0) }; // F_DUPFD_CLOEXEC
                if hi >= 0 {
                    unsafe { syscall6(nr::CLOSE, *fd as u64, 0, 0, 0, 0, 0) };
                    *fd = hi as i32;
                }
            }
        } else {
            vpipe = [-1, -1];
        }
    }
    let r = fork_process(flags, ptid, ctid);
    if r == 0 {
        if vpipe[0] >= 0 {
            unsafe { syscall6(nr::CLOSE, vpipe[0] as u64, 0, 0, 0, 0, 0) };
        }
        let sh = shared();
        sh.pid.store(unsafe { syscall6(nr::GETPID, 0, 0, 0, 0, 0, 0) } as u64, Ordering::Relaxed);
        sh.n_threads.store(1, Ordering::Relaxed);
        {
            let mut g = sh.lock();
            g.persist_from = g.cache.index.len();
        }
        th.tid = super::rt::gettid();
        // the other guest threads do not exist in the child
        super::rt::forget_other_threads(&mut th.st.interrupt);
        if stack != 0 {
            th.st.x[31] = stack;
        }
        if settls {
            th.st.tpidr = tls;
        }
    } else if vpipe[0] >= 0 {
        unsafe { syscall6(nr::CLOSE, vpipe[1] as u64, 0, 0, 0, 0, 0) };
        if r > 0 {
            let mut b = 0u8;
            // EOF when the child has executed a program or exited (EINTR: retry)
            while unsafe { syscall6(nr::READ, vpipe[0] as u64, &mut b as *mut u8 as u64, 1, 0, 0, 0) } == -4 {}
        }
        unsafe { syscall6(nr::CLOSE, vpipe[0] as u64, 0, 0, 0, 0, 0) };
    }
    r
}

/// Fork the translator for a guest fork (clone without CLONE_VM). Other host threads may
/// hold locks at that moment, and the child would inherit them held by threads it does not
/// have: so the translator's own locks are taken first, in a fixed order (the seccomp
/// filters, then the runtime lock), and the C library's fork() takes its internal ones (the
/// allocator's lock, stdio, the thread list) and resets them in the child. The guest's
/// clone flags that fork() has no argument for are done here: CLONE_PARENT_SETTID in the
/// parent, CLONE_CHILD_SETTID and CLONE_CHILD_CLEARTID in the child. Clones that fork()
/// cannot express (an exit signal other than SIGCHLD, namespace flags, ...) still go to the
/// kernel directly, with the translator's locks held.
fn fork_process(flags: u64, ptid: u64, ctid: u64) -> i64 {
    extern "C" {
        fn fork() -> i32;
    }
    const SIGCHLD: u64 = 17;
    let simple = flags & !(0xff | CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) == 0
        && flags & 0xff == SIGCHLD;
    // lazily initialized state must not be half-initialized by another thread at the fork
    let _ = super::tcache::settings();
    let _filters = super::seccomp::lock_for_fork();
    let _g = shared().lock();
    if !simple {
        return unsafe { syscall6(nr::CLONE, flags, 0, ptid, ctid, 0, 0) };
    }
    let r = unsafe { fork() } as i64;
    if r < 0 {
        return -(std::io::Error::last_os_error().raw_os_error().unwrap_or(11) as i64);
    }
    unsafe {
        if r > 0 && flags & CLONE_PARENT_SETTID != 0 && ptid != 0 {
            (ptid as *mut u32).write_volatile(r as u32);
        }
        if r == 0 {
            let tid = super::rt::gettid();
            if flags & CLONE_CHILD_SETTID != 0 && ctid != 0 {
                (ctid as *mut u32).write_volatile(tid as u32);
            }
            if flags & CLONE_CHILD_CLEARTID != 0 {
                syscall6(96, ctid, 0, 0, 0, 0, 0); // set_tid_address
            }
        }
    }
    r
}

pub use super::rt::gettid;

/// The 64-bit AArch64 ELF check used by execve.
pub fn is_a64_elf(path: &str) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut h = [0u8; 20];
    use std::io::Read;
    if f.read_exact(&mut h).is_err() {
        return false;
    }
    &h[0..4] == b"\x7fELF" && h[4] == 2 && u16::from_le_bytes([h[18], h[19]]) == crate::elf::EM_AARCH64
}

fn ptr_array(p: u64) -> Vec<u64> {
    let mut v = Vec::new();
    if p == 0 {
        return v;
    }
    let mut a = p as *const u64;
    unsafe {
        while *a != 0 {
            v.push(*a);
            a = a.add(1);
        }
    }
    v
}

const AT_FDCWD_U: u64 = -100i64 as u64;
const AT_EMPTY_PATH: u64 = 0x1000;

/// execve(path, argv, envp), or execveat(dirfd, path, argv, envp, flags). An AArch64 program
/// is run under the translator again (`/proc/self/exe --a64rv-exec -L root -0 argv0 path
/// args...`), with the guest's argv[0] and environment; anything else is executed by the
/// host. /proc/self/exe is the guest's view of it (the program, or its launcher, which is
/// a native executable).
fn execve(a: &[u64; 6], dirfd: u64, flags: u64) -> i64 {
    let host_exec = |a: &[u64; 6]| {
        if dirfd == AT_FDCWD_U && flags == 0 {
            host(nr::EXECVE, a)
        } else {
            host(281, &[dirfd, a[0], a[1], a[2], flags, 0])
        }
    };
    let Some(mut path) = cstr_at(a[0]) else { return EFAULT };
    if is_self_exe(&path) {
        path = shared().cfg.self_path.clone();
    } else if dirfd != AT_FDCWD_U && (path.is_empty() && flags & AT_EMPTY_PATH != 0) {
        path = format!("/proc/self/fd/{}", dirfd as i64);
    } else if dirfd != AT_FDCWD_U && !path.starts_with('/') {
        path = format!("/proc/self/fd/{}/{path}", dirfd as i64);
    }
    let sysroot = &shared().cfg.sysroot;
    if let Some(root) = sysroot {
        if path.starts_with('/') && !is_a64_elf(&path) && is_a64_elf(&format!("{root}{path}")) {
            path = format!("{root}{path}");
        }
    }
    let filtered = super::seccomp::active();
    if filtered && path == shared().cfg.self_path && shared().cfg.self_path != shared().cfg.exe_path {
        // the launcher, under seccomp: its program, so that the filters go along
        path = shared().cfg.exe_path.clone();
    }
    if !is_a64_elf(&path) {
        if filtered {
            return -13; // EACCES: nothing would apply the seccomp filters to a native program
        }
        // (a launcher's /proc/self/exe is the launcher for the host too)
        return host_exec(a);
    }
    // this process's translations go to the persistent cache before its image does
    shared().lock().persist(false);
    let argv = ptr_array(a[1]);
    let mut strs: Vec<Vec<u8>> = vec![b"a64rv\0".to_vec(), b"--a64rv-exec\0".to_vec()];
    if let Some(root) = sysroot {
        strs.push(b"-L\0".to_vec());
        strs.push(format!("{root}\0").into_bytes());
    }
    strs.push(b"-0\0".to_vec());
    let mut argv0 = argv.first().map(|&p| cbytes_at(p)).unwrap_or_else(|| path.clone().into_bytes());
    argv0.push(0);
    strs.push(argv0);
    strs.push(format!("{path}\0").into_bytes());
    for &p in argv.iter().skip(1) {
        let mut s = cbytes_at(p);
        s.push(0);
        strs.push(s);
    }
    let mut ptrs: Vec<u64> = strs.iter().map(|s| s.as_ptr() as u64).collect();
    ptrs.push(0);
    // the environment: the guest's, and the seccomp filters (which the guest cannot set)
    let mut envp = a[2];
    let mut env_strs: Vec<Vec<u8>> = Vec::new();
    let mut env_ptrs: Vec<u64> = Vec::new();
    if filtered || ptr_array(a[2]).iter().any(|&p| cbytes_at(p).starts_with(b"A64RV_SECCOMP=")) {
        for &p in &ptr_array(a[2]) {
            let mut e = cbytes_at(p);
            if !e.starts_with(b"A64RV_SECCOMP=") {
                e.push(0);
                env_strs.push(e);
            }
        }
        if let Some(f) = super::seccomp::to_env() {
            env_strs.push(format!("{f}\0").into_bytes());
        }
        env_ptrs = env_strs.iter().map(|s| s.as_ptr() as u64).collect();
        env_ptrs.push(0);
        envp = env_ptrs.as_ptr() as u64;
    }
    let exe = b"/proc/self/exe\0";
    let r = unsafe { syscall6(nr::EXECVE, exe.as_ptr() as u64, ptrs.as_ptr() as u64, envp, 0, 0, 0) };
    drop((env_strs, env_ptrs));
    r
}

pub fn name(nr: u64) -> &'static str {
    match nr {
        17 => "getcwd",
        23 => "dup",
        46 => "ftruncate",
        73 => "ppoll",
        122 => "sched_setaffinity",
        123 => "sched_getaffinity",
        132 => "sigaltstack",
        233 => "madvise",
        228 => "mlock",
        232 => "mincore",
        283 => "membarrier",
        279 => "memfd_create",
        20 => "epoll_create1",
        21 => "epoll_ctl",
        22 => "epoll_pwait",
        19 => "eventfd2",
        198 => "socket",
        203 => "connect",
        435 => "clone3",
        24 => "dup3",
        25 => "fcntl",
        29 => "ioctl",
        34 => "mkdirat",
        35 => "unlinkat",
        38 => "renameat",
        48 => "faccessat",
        49 => "chdir",
        56 => "openat",
        57 => "close",
        59 => "pipe2",
        61 => "getdents64",
        62 => "lseek",
        63 => "read",
        64 => "write",
        65 => "readv",
        66 => "writev",
        67 => "pread64",
        78 => "readlinkat",
        79 => "newfstatat",
        80 => "fstat",
        93 => "exit",
        94 => "exit_group",
        96 => "set_tid_address",
        98 => "futex",
        99 => "set_robust_list",
        101 => "nanosleep",
        113 => "clock_gettime",
        124 => "sched_yield",
        129 => "kill",
        131 => "tgkill",
        134 => "rt_sigaction",
        135 => "rt_sigprocmask",
        160 => "uname",
        167 => "prctl",
        172 => "getpid",
        174 => "getuid",
        178 => "gettid",
        214 => "brk",
        215 => "munmap",
        216 => "mremap",
        220 => "clone",
        221 => "execve",
        222 => "mmap",
        226 => "mprotect",
        260 => "wait4",
        261 => "prlimit64",
        278 => "getrandom",
        291 => "statx",
        293 => "rseq",
        _ => "syscall",
    }
}

