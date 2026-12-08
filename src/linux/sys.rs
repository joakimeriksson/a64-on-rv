//! Raw RISC-V Linux system calls (no libc wrapper, so nothing touches errno or the
//! translator's own state behind its back).

use core::arch::asm;

pub mod nr {
    pub const FCNTL: u64 = 25;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const PREAD64: u64 = 67;
    pub const READLINKAT: u64 = 78;
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const KILL: u64 = 129;
    pub const RT_SIGACTION: u64 = 134;
    pub const UNAME: u64 = 160;
    pub const GETPID: u64 = 172;
    pub const GETUID: u64 = 174;
    pub const GETEUID: u64 = 175;
    pub const GETGID: u64 = 176;
    pub const GETEGID: u64 = 177;
    pub const BRK: u64 = 214;
    pub const MUNMAP: u64 = 215;
    pub const MREMAP: u64 = 216;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const RISCV_FLUSH_ICACHE: u64 = 259;
    pub const RENAMEAT2: u64 = 276;
    pub const GETRANDOM: u64 = 278;
}

pub const PROT_NONE: u64 = 0;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_FIXED: u64 = 0x10;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const MAP_NORESERVE: u64 = 0x4000;
pub const MAP_GROWSDOWN: u64 = 0x0100;
pub const MAP_STACK: u64 = 0x2_0000;
pub const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
pub const AT_FDCWD: i64 = -100;

/// # Safety
/// A raw system call: the caller is responsible for the meaning of the arguments.
#[inline(always)]
pub unsafe fn syscall6(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
    asm!("ecall",
        inlateout("a0") a0 => ret,
        in("a1") a1, in("a2") a2, in("a3") a3, in("a4") a4, in("a5") a5,
        in("a7") n,
        options(nostack));
    ret
}

/// Arguments of `a64rv_safe_syscall`.
#[repr(C)]
pub struct SafeCall {
    /// The thread's pending-signal word (set by the signal handler) and its signal mask.
    pub pending: *const u64,
    pub mask: u64,
    pub nr: u64,
    pub args: [u64; 6],
}

// a64rv_safe_syscall(&SafeCall) -> result: a system call that does not start when a signal
// the thread does not block is pending. A signal that arrives between the check and the
// ecall would otherwise wait until the call returns (possibly blocking for a long time):
// the signal handler moves a thread whose PC is in [a64rv_safe_start, a64rv_safe_end)
// to a64rv_safe_intr, which returns -EINTR as if the call had been interrupted.
core::arch::global_asm!(
    ".text",
    ".globl a64rv_safe_syscall",
    ".globl a64rv_safe_start",
    ".globl a64rv_safe_end",
    ".globl a64rv_safe_intr",
    "a64rv_safe_syscall:",
    "mv t0, a0",
    "ld a7, 16(t0)",
    "ld a0, 24(t0)",
    "ld a1, 32(t0)",
    "ld a2, 40(t0)",
    "ld a3, 48(t0)",
    "ld a4, 56(t0)",
    "ld a5, 64(t0)",
    "ld t2, 8(t0)",
    "ld t0, 0(t0)",
    "a64rv_safe_start:",
    "ld t1, 0(t0)",
    "andn t1, t1, t2",
    "bnez t1, a64rv_safe_intr",
    "ecall",
    "a64rv_safe_end:",
    "ret",
    "a64rv_safe_intr:",
    "li a0, -4",
    "ret",
);

extern "C" {
    fn a64rv_safe_syscall(c: *const SafeCall) -> i64;
    pub fn a64rv_safe_start();
    pub fn a64rv_safe_end();
    pub fn a64rv_safe_intr();
}

/// # Safety
/// A raw system call; `c.pending` must be valid.
pub unsafe fn safe_syscall(c: &SafeCall) -> i64 {
    a64rv_safe_syscall(c)
}

pub fn is_err(r: i64) -> bool {
    (-4095..0).contains(&r)
}

pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: i64, off: u64) -> i64 {
    unsafe { syscall6(nr::MMAP, addr, len, prot, flags, fd as u64, off) }
}

pub fn munmap(addr: u64, len: u64) -> i64 {
    unsafe { syscall6(nr::MUNMAP, addr, len, 0, 0, 0, 0) }
}

pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    unsafe { syscall6(nr::MPROTECT, addr, len, prot, 0, 0, 0) }
}

pub fn pread(fd: i64, buf: *mut u8, len: u64, off: u64) -> i64 {
    unsafe { syscall6(nr::PREAD64, fd as u64, buf as u64, len, off, 0, 0) }
}

pub fn write(fd: i64, b: &[u8]) -> i64 {
    unsafe { syscall6(nr::WRITE, fd as u64, b.as_ptr() as u64, b.len() as u64, 0, 0, 0) }
}

pub fn exit_group(code: i32) -> ! {
    unsafe {
        syscall6(nr::EXIT_GROUP, code as u64, 0, 0, 0, 0, 0);
    }
    unreachable!()
}

pub fn flush_icache(start: u64, end: u64) {
    unsafe {
        syscall6(nr::RISCV_FLUSH_ICACHE, start, end, 0, 0, 0, 0);
    }
}

/// Random bytes that never wait for the kernel's entropy pool, as the kernel's own AT_RANDOM
/// does not: GRND_INSECURE (Linux 5.6), else a blocking call. (Early after boot, on a machine
/// without a hardware random number generator, a blocking call can wait for many seconds.)
pub fn getrandom(buf: &mut [u8]) {
    const GRND_INSECURE: u64 = 4;
    unsafe {
        let r = syscall6(nr::GETRANDOM, buf.as_mut_ptr() as u64, buf.len() as u64, GRND_INSECURE, 0, 0, 0);
        if r != buf.len() as i64 {
            syscall6(nr::GETRANDOM, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
        }
    }
}

/// The translator's own messages go to a private duplicate of stderr (the guest may close
/// fd 2 before it exits, as coreutils does).
pub static LOG_FD: core::sync::atomic::AtomicI64 = core::sync::atomic::AtomicI64::new(2);

pub fn init_log_fd() {
    // fcntl(2, F_DUPFD_CLOEXEC, 900)
    let r = unsafe { syscall6(nr::FCNTL, 2, 1030, 900, 0, 0, 0) };
    if r >= 0 {
        LOG_FD.store(r, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Print to the log without allocation (usable in a signal handler).
pub fn eprint_raw(s: &str) {
    write(LOG_FD.load(core::sync::atomic::Ordering::Relaxed), s.as_bytes());
}

pub fn log_line(s: &str) {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s.as_bytes());
    v.push(b'\n');
    write(LOG_FD.load(core::sync::atomic::Ordering::Relaxed), &v);
}

/// eprintln! to the translator's log fd.
#[macro_export]
macro_rules! rtlog {
    ($($t:tt)*) => { $crate::linux::sys::log_line(&format!($($t)*)) };
}

pub fn fmt_hex(mut v: u64, out: &mut [u8; 18]) -> &str {
    out[0] = b'0';
    out[1] = b'x';
    for k in (2..18).rev() {
        out[k] = b"0123456789abcdef"[(v & 15) as usize];
        v >>= 4;
    }
    core::str::from_utf8(&out[..]).unwrap()
}
