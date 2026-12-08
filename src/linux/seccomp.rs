//! seccomp for the guest, emulated: the host kernel may not have it (the VisionFive 2's
//! does not), and a host filter could not tell the guest's system calls from the
//! translator's own anyway. The guest's classic BPF filters run here, on the guest's system
//! calls as the arm64 kernel would see them (AUDIT_ARCH_AARCH64, arm64 numbers, the guest's
//! registers, the PC after the SVC), before the call is made; the translator's own calls
//! are not filtered.
//!
//! Supported: SECCOMP_SET_MODE_STRICT and SECCOMP_SET_MODE_FILTER (seccomp(2) and
//! prctl(PR_SET_SECCOMP)), several filters with the kernel's precedence of actions, the
//! actions KILL_PROCESS, KILL_THREAD, TRAP (SIGSYS with SYS_SECCOMP and the call's details),
//! ERRNO, LOG and ALLOW (TRACE and USER_NOTIF act as with no tracer or listener: ENOSYS),
//! SECCOMP_GET_ACTION_AVAIL, PR_GET_SECCOMP. Filters are inherited by threads and child
//! processes and kept across execve: an AArch64 program is started with them (passed to the
//! new translator process in its environment, out of the guest's reach), while executing a
//! native program fails with EACCES, since nothing would filter its calls.
//!
//! Differences: filters apply to the whole process (as if installed with TSYNC); no
//! user-notification listeners. The guest shares its address space with the translator,
//! so code that writes into the translator's memory can bypass the filter: this enforces a
//! program's policy on itself and on well-behaved children, it is not a boundary against
//! hostile code (namespaces, e.g. bubblewrap's, still are: the kernel enforces those).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

pub const AUDIT_ARCH_AARCH64: u32 = 0xc000_00b7;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_KILL_THREAD: u32 = 0;
const RET_TRAP: u32 = 0x0003_0000;
const RET_ERRNO: u32 = 0x0005_0000;
const RET_USER_NOTIF: u32 = 0x7fc0_0000;
const RET_TRACE: u32 = 0x7ff0_0000;
const RET_LOG: u32 = 0x7ffc_0000;
const RET_ALLOW: u32 = 0x7fff_0000;
const ACTION_FULL: u32 = 0xffff_0000;
const BPF_MAXINSNS: usize = 4096;
pub const ENV: &str = "A64RV_SECCOMP";

#[derive(Clone, Copy)]
struct Insn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

/// The installed filters, oldest first (strict mode is a filter too).
static FILTERS: RwLock<Vec<Vec<Insn>>> = RwLock::new(Vec::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// What to do with a system call.
pub enum Verdict {
    Allow,
    Errno(i64),
    Trap(u32),
    KillThread,
    KillProcess,
    /// strict mode: SIGKILL
    Kill9,
}

/// seccomp_data, as the filter reads it.
fn data(nr: u64, pc: u64, a: &[u64; 6]) -> [u8; 64] {
    let mut d = [0u8; 64];
    d[0..4].copy_from_slice(&(nr as u32).to_le_bytes());
    d[4..8].copy_from_slice(&AUDIT_ARCH_AARCH64.to_le_bytes());
    d[8..16].copy_from_slice(&pc.to_le_bytes());
    for (i, v) in a.iter().enumerate() {
        d[16 + 8 * i..24 + 8 * i].copy_from_slice(&v.to_le_bytes());
    }
    d
}

fn run(prog: &[Insn], d: &[u8; 64]) -> u32 {
    let (mut acc, mut x) = (0u32, 0u32);
    let mut mem = [0u32; 16];
    let mut pc = 0usize;
    while pc < prog.len() {
        let i = prog[pc];
        pc += 1;
        let k = i.k;
        match i.code {
            0x20 => acc = u32::from_le_bytes(d[k as usize..k as usize + 4].try_into().unwrap()), // ld [k]
            0x80 => acc = 64,                                                                      // ld len
            0x81 => x = 64,                                                                        // ldx len
            0x00 => acc = k,                                                                       // ld #k
            0x01 => x = k,                                                                         // ldx #k
            0x60 => acc = mem[k as usize],                                                         // ld M[k]
            0x61 => x = mem[k as usize],                                                           // ldx M[k]
            0x02 => mem[k as usize] = acc,                                                         // st
            0x03 => mem[k as usize] = x,                                                           // stx
            0x04 => acc = acc.wrapping_add(k),
            0x0c => acc = acc.wrapping_add(x),
            0x14 => acc = acc.wrapping_sub(k),
            0x1c => acc = acc.wrapping_sub(x),
            0x24 => acc = acc.wrapping_mul(k),
            0x2c => acc = acc.wrapping_mul(x),
            0x34 => acc /= k, // (k != 0: checked when installed)
            0x3c => acc = acc.checked_div(x).unwrap_or(0),
            0x94 => acc %= k,
            0x9c => acc = acc.checked_rem(x).unwrap_or(0),
            0x44 => acc |= k,
            0x4c => acc |= x,
            0x54 => acc &= k,
            0x5c => acc &= x,
            0x64 => acc = acc.checked_shl(k).unwrap_or(0),
            0x6c => acc = acc.checked_shl(x).unwrap_or(0),
            0x74 => acc = acc.checked_shr(k).unwrap_or(0),
            0x7c => acc = acc.checked_shr(x).unwrap_or(0),
            0xa4 => acc ^= k,
            0xac => acc ^= x,
            0x84 => acc = acc.wrapping_neg(),
            0x05 => pc += k as usize, // ja
            0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d | 0x45 | 0x4d => {
                let v = if i.code & 0x08 != 0 { x } else { k };
                let c = match i.code & 0xf0 {
                    0x10 => acc == v,
                    0x20 => acc > v,
                    0x30 => acc >= v,
                    _ => acc & v != 0,
                };
                pc += if c { i.jt } else { i.jf } as usize;
            }
            0x06 => return k,   // ret #k
            0x16 => return acc, // ret a
            0x07 => x = acc,    // tax
            0x87 => acc = x,    // txa
            _ => return RET_KILL_THREAD,
        }
    }
    RET_KILL_THREAD
}

/// Check a program as the kernel does: known instructions, forward jumps inside it,
/// aligned loads inside seccomp_data, scratch memory indexes, no division by a zero
/// constant, a return at the end.
fn check(prog: &[Insn]) -> bool {
    if prog.is_empty() || prog.len() > BPF_MAXINSNS {
        return false;
    }
    let n = prog.len();
    for (pc, i) in prog.iter().enumerate() {
        let ok = match i.code {
            0x20 => i.k < 64 && i.k % 4 == 0,
            0x80 | 0x81 | 0x00 | 0x01 | 0x07 | 0x87 | 0x84 | 0x06 | 0x16 => true,
            0x60 | 0x61 | 0x02 | 0x03 => i.k < 16,
            0x04 | 0x0c | 0x14 | 0x1c | 0x24 | 0x2c | 0x3c | 0x9c | 0x44 | 0x4c | 0x54 | 0x5c | 0x64 | 0x6c | 0x74 | 0x7c | 0xa4 | 0xac => true,
            0x34 | 0x94 => i.k != 0,
            0x05 => (pc + 1).checked_add(i.k as usize).map(|t| t < n).unwrap_or(false),
            0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d | 0x45 | 0x4d => pc + 1 + (i.jt.max(i.jf) as usize) < n,
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    matches!(prog[n - 1].code, 0x06 | 0x16)
}

fn precedence(action: u32) -> u32 {
    match action & ACTION_FULL {
        RET_KILL_PROCESS => 0,
        RET_KILL_THREAD => 1,
        RET_TRAP => 2,
        RET_ERRNO => 3,
        RET_USER_NOTIF => 4,
        RET_TRACE => 5,
        RET_LOG => 6,
        RET_ALLOW => 7,
        _ => 0, // unknown actions kill the process, as in the kernel
    }
}

/// The verdict of the installed filters on a guest system call.
pub fn verdict(nr: u64, pc: u64, a: &[u64; 6]) -> Verdict {
    let d = data(nr, pc, a);
    let filters = FILTERS.read().unwrap_or_else(|e| e.into_inner());
    // newest first: on a tie the most recently installed filter's data wins
    let mut best = RET_ALLOW;
    for f in filters.iter().rev() {
        if f.is_empty() {
            // strict mode
            if !matches!(nr, 63 | 64 | 93 | 139) {
                return Verdict::Kill9;
            }
            continue;
        }
        let r = run(f, &d);
        if precedence(r) < precedence(best) {
            best = r;
        }
    }
    let data = best & 0xffff;
    match best & ACTION_FULL {
        RET_ALLOW | RET_LOG => Verdict::Allow,
        RET_ERRNO => Verdict::Errno(data.min(4095) as i64),
        RET_TRAP => Verdict::Trap(data),
        RET_TRACE | RET_USER_NOTIF => Verdict::Errno(38),
        RET_KILL_THREAD => Verdict::KillThread,
        _ => Verdict::KillProcess,
    }
}

fn no_new_privs() -> bool {
    unsafe { super::sys::syscall6(167, 39, 0, 0, 0, 0, 0) == 1 } // PR_GET_NO_NEW_PRIVS
}

/// Held across a fork, so that no other thread holds the filters (a reader in the middle of
/// a check) in the child.
pub fn lock_for_fork() -> ForkGuard {
    ForkGuard(FILTERS.write().unwrap_or_else(|e| e.into_inner()))
}
pub struct ForkGuard(#[allow(dead_code)] std::sync::RwLockWriteGuard<'static, Vec<Vec<Insn>>>);

fn install(prog: Vec<Insn>) {
    FILTERS.write().unwrap_or_else(|e| e.into_inner()).push(prog);
    ACTIVE.store(true, Ordering::Release);
}

/// Read a guest `struct sock_fprog` (u16 len, pointer to len 8-byte instructions).
fn read_prog(p: u64) -> Option<Vec<Insn>> {
    if p == 0 {
        return None;
    }
    let len = unsafe { (p as *const u16).read_unaligned() } as usize;
    let f = unsafe { ((p + 8) as *const u64).read_unaligned() };
    if len == 0 || len > BPF_MAXINSNS || f == 0 {
        return None;
    }
    Some(
        (0..len)
            .map(|k| {
                let w = unsafe { ((f + 8 * k as u64) as *const u64).read_unaligned() };
                Insn { code: w as u16, jt: (w >> 16) as u8, jf: (w >> 24) as u8, k: (w >> 32) as u32 }
            })
            .collect(),
    )
}

/// seccomp(op, flags, args).
pub fn sys_seccomp(op: u64, flags: u64, args: u64) -> i64 {
    const EINVAL: i64 = -22;
    match op {
        0 => {
            // SECCOMP_SET_MODE_STRICT
            if flags != 0 || args != 0 {
                return EINVAL;
            }
            install(Vec::new());
            0
        }
        1 => {
            // SECCOMP_SET_MODE_FILTER: TSYNC, LOG, SPEC_ALLOW, TSYNC_ESRCH, WAIT_KILLABLE_RECV
            if flags & !(1 | 2 | 4 | 16 | 32) != 0 {
                return EINVAL; // (NEW_LISTENER is not supported)
            }
            if !no_new_privs() {
                return -13; // EACCES (no CAP_SYS_ADMIN check: no_new_privs is required here)
            }
            let Some(prog) = read_prog(args) else { return -14 };
            if !check(&prog) {
                return EINVAL;
            }
            install(prog);
            0
        }
        2 => {
            // SECCOMP_GET_ACTION_AVAIL
            if args == 0 {
                return -14;
            }
            let a = unsafe { (args as *const u32).read_unaligned() };
            match a {
                RET_KILL_PROCESS | RET_KILL_THREAD | RET_TRAP | RET_ERRNO | RET_LOG | RET_ALLOW => 0,
                _ => -95, // EOPNOTSUPP
            }
        }
        _ => EINVAL,
    }
}

/// prctl(PR_SET_SECCOMP, mode, prog) and prctl(PR_GET_SECCOMP).
pub fn prctl(option: u64, mode: u64, prog: u64) -> i64 {
    match option {
        21 => {
            if active() {
                2
            } else {
                0
            }
        }
        _ => match mode {
            1 => sys_seccomp(0, 0, 0),
            2 => sys_seccomp(1, 0, prog),
            _ => -22,
        },
    }
}

/// The filters for a new translator process (execve), as an environment entry.
pub fn to_env() -> Option<String> {
    if !active() {
        return None;
    }
    let filters = FILTERS.read().unwrap_or_else(|e| e.into_inner());
    let mut s = format!("{ENV}=");
    for f in filters.iter() {
        s.push_str(&format!("{:x}:", f.len()));
        for i in f {
            s.push_str(&format!("{:016x}", (i.code as u64) | (i.jt as u64) << 16 | (i.jf as u64) << 24 | (i.k as u64) << 32));
        }
        s.push(';');
    }
    Some(s)
}

/// Install the filters a guest that executed this program had (at start-up). A malformed
/// value stops the program: running it unfiltered is not an option.
pub fn from_env() {
    let Ok(v) = std::env::var(ENV) else { return };
    for part in v.split(';').filter(|p| !p.is_empty()) {
        let parsed = (|| {
            let (n, body) = part.split_once(':')?;
            let n = usize::from_str_radix(n, 16).ok()?;
            if body.len() != 16 * n {
                return None;
            }
            let prog: Option<Vec<Insn>> = (0..n)
                .map(|k| {
                    let w = u64::from_str_radix(&body[16 * k..16 * k + 16], 16).ok()?;
                    Some(Insn { code: w as u16, jt: (w >> 16) as u8, jf: (w >> 24) as u8, k: (w >> 32) as u32 })
                })
                .collect();
            let prog = prog?;
            if !prog.is_empty() && !check(&prog) {
                return None;
            }
            Some(prog)
        })();
        match parsed {
            Some(p) => install(p),
            None => {
                crate::rtlog!("a64rv: invalid {ENV} in the environment; stopping");
                super::sys::exit_group(126);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ins(code: u16, jt: u8, jf: u8, k: u32) -> Insn {
        Insn { code, jt, jf, k }
    }

    #[test]
    fn filter() {
        // arch check, then getppid (173) -> ERRNO(EPERM), getuid (174) -> TRAP, else ALLOW
        let p = vec![
            ins(0x20, 0, 0, 4),
            ins(0x15, 1, 0, AUDIT_ARCH_AARCH64),
            ins(0x06, 0, 0, RET_KILL_PROCESS),
            ins(0x20, 0, 0, 0),
            ins(0x15, 0, 1, 173),
            ins(0x06, 0, 0, RET_ERRNO | 1),
            ins(0x15, 0, 1, 174),
            ins(0x06, 0, 0, RET_TRAP | 7),
            ins(0x06, 0, 0, RET_ALLOW),
        ];
        assert!(check(&p));
        let d = |nr| data(nr, 0, &[0; 6]);
        assert_eq!(run(&p, &d(173)), RET_ERRNO | 1);
        assert_eq!(run(&p, &d(174)), RET_TRAP | 7);
        assert_eq!(run(&p, &d(64)), RET_ALLOW);
        assert!(!check(&[ins(0x15, 5, 0, 1), ins(0x06, 0, 0, 0)]));
        assert!(!check(&[ins(0x20, 0, 0, 2), ins(0x06, 0, 0, 0)]));
        assert!(!check(&[ins(0x20, 0, 0, 0)]));
    }
}
