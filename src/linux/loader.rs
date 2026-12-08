//! Loading an AArch64 ELF executable into the (shared) address space and building the
//! initial stack the way Linux/arm64 does.
//!
//! Guest addresses are host addresses: segments are mapped at their link address (ET_EXEC)
//! or at an address the kernel picks (ET_DYN, i.e. static-PIE), and the guest's pointers are
//! used directly by translated code and system calls.

use super::sys::*;
use crate::elf::*;
use std::os::unix::io::AsRawFd;

pub const PAGE: u64 = 4096;

fn page_down(v: u64) -> u64 {
    v & !(PAGE - 1)
}
fn page_up(v: u64) -> u64 {
    (v + PAGE - 1) & !(PAGE - 1)
}

pub struct Loaded {
    pub elf: Elf,
    /// Added to every ELF virtual address (0 for ET_EXEC).
    pub bias: u64,
    pub entry: u64,
    /// AT_PHDR value.
    pub phdr: u64,
    /// End of the highest segment, page aligned: the initial program break.
    pub brk: u64,
    /// Executable ranges [start, end) in guest addresses, with the file offset of `start`.
    pub exec: Vec<(u64, u64, u64)>,
}

pub fn load_elf(path: &str) -> Result<Loaded, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let fd = file.as_raw_fd() as i64;
    let mut head = vec![0u8; 4096];
    let n = pread(fd, head.as_mut_ptr(), head.len() as u64, 0);
    if n < 0 {
        return Err(format!("{path}: read failed ({n})"));
    }
    head.truncate(n as usize);
    let mut read_at = |off: u64, len: usize| -> Option<Vec<u8>> {
        let mut b = vec![0u8; len];
        let r = pread(fd, b.as_mut_ptr(), len as u64, off);
        if r == len as i64 {
            Some(b)
        } else {
            None
        }
    };
    let elf = Elf::parse(&head, &mut read_at).map_err(|e| format!("{path}: {e}"))?;
    let (lo, hi) = elf.span();
    let lo_p = page_down(lo);
    let size = page_up(hi) - lo_p;
    if size == 0 {
        return Err(format!("{path}: no loadable segments"));
    }

    // Reserve the whole span, readable and writable while the segments are filled in.
    let bias = if elf.e_type == ET_EXEC {
        let r = mmap(lo_p, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
        if is_err(r) || r as u64 != lo_p {
            return Err(format!("{path}: cannot map {lo_p:#x}..{:#x} (error {r})", lo_p + size));
        }
        0
    } else {
        let r = mmap(0, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if is_err(r) {
            return Err(format!("{path}: cannot reserve {size:#x} bytes (error {r})"));
        }
        r as u64 - lo_p
    };

    // File contents: map the file's pages privately where the segment is page congruent and
    // does not share a page with the previous segment; copy with pread otherwise.
    let mut prev_end = 0u64;
    for p in elf.loads() {
        let start = p.vaddr + bias;
        let fend = start + p.filesz;
        if p.filesz > 0
            && (p.vaddr.wrapping_sub(p.offset)) % PAGE == 0
            && page_down(start) >= prev_end
        {
            let ms = page_down(start);
            let len = page_up(fend) - ms;
            let r = mmap(ms, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd, page_down(p.offset));
            if !is_err(r) {
                // Like the kernel, zero the rest of the last file page of a writable segment:
                // it holds .bss, and ld.so's early allocator uses the space after its .bss.
                if p.flags & PF_W != 0 || p.memsz > p.filesz {
                    unsafe { std::ptr::write_bytes(fend as *mut u8, 0, (page_up(fend) - fend) as usize) };
                }
                prev_end = page_up(start + p.memsz);
                continue;
            }
        }
        prev_end = page_up(start + p.memsz);
        if p.filesz > 0 {
            let dst = (p.vaddr + bias) as *mut u8;
            let mut done = 0u64;
            while done < p.filesz {
                let r = pread(fd, unsafe { dst.add(done as usize) }, p.filesz - done, p.offset + done);
                if r <= 0 {
                    return Err(format!("{path}: short read of segment at {:#x}", p.vaddr));
                }
                done += r as u64;
            }
        }
    }

    // Final protections: per page, the union of the segments that touch it. Executable
    // segments stay readable (the translator reads guest code) but are never host-executable.
    let mut exec = Vec::new();
    let mut pages: Vec<(u64, u64, u64)> = Vec::new(); // (start, end, prot)
    for p in elf.loads() {
        let s = page_down(p.vaddr + bias);
        let e = page_up(p.vaddr + bias + p.memsz);
        let mut prot = 0;
        if p.flags & (PF_R | PF_X) != 0 {
            prot |= PROT_READ;
        }
        if p.flags & PF_W != 0 {
            prot |= PROT_WRITE | PROT_READ;
        }
        if p.flags & PF_X != 0 {
            exec.push((p.vaddr + bias, p.vaddr + bias + p.memsz, p.offset));
        }
        pages.push((s, e, prot));
    }
    for &(s, e, prot) in &pages {
        mprotect(s, e - s, prot);
    }
    for a in &pages {
        for b in &pages {
            // a page shared by two segments gets both segments' permissions
            let (s, e) = (a.0.max(b.0), a.1.min(b.1));
            if s < e && a.2 != b.2 {
                mprotect(s, e - s, a.2 | b.2);
            }
        }
    }

    let phdr = elf.phdr_vaddr().map(|v| v + bias).unwrap_or(0);
    Ok(Loaded { entry: elf.entry + bias, phdr, brk: page_up(hi + bias), bias, exec, elf })
}

pub mod at {
    pub const NULL: u64 = 0;
    pub const PHDR: u64 = 3;
    pub const PHENT: u64 = 4;
    pub const PHNUM: u64 = 5;
    pub const PAGESZ: u64 = 6;
    pub const BASE: u64 = 7;
    pub const FLAGS: u64 = 8;
    pub const ENTRY: u64 = 9;
    pub const UID: u64 = 11;
    pub const EUID: u64 = 12;
    pub const GID: u64 = 13;
    pub const EGID: u64 = 14;
    pub const PLATFORM: u64 = 15;
    pub const HWCAP: u64 = 16;
    pub const CLKTCK: u64 = 17;
    pub const SECURE: u64 = 23;
    pub const RANDOM: u64 = 25;
    pub const HWCAP2: u64 = 26;
    pub const EXECFN: u64 = 31;
}

/// HWCAP bits advertised to the guest: what is implemented, consistent with the ID registers
/// MRS reads (`decode::ID_AA64ISAR0`): FP, ASIMD, AES, PMULL, SHA1, SHA2, CRC32, CPUID (MRS
/// of the ID registers works), SHA3, SHA512. Not: LSE atomics, SVE, PAC, half precision, ...
pub const GUEST_HWCAP: u64 = (1 << 0) | (1 << 1) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 11) | (1 << 17) | (1 << 21);
pub const GUEST_HWCAP2: u64 = 0;

pub const STACK_SIZE: u64 = 8 << 20;

/// Allocate the guest stack and fill in argc/argv/envp/auxv. Returns the initial SP.
/// `interp_base` is the dynamic linker's load address (AT_BASE), 0 for a static program.
pub fn setup_stack(ld: &Loaded, interp_base: u64, execfn: &str, args: &[String], envs: &[String]) -> Result<u64, String> {
    // MAP_GROWSDOWN: the kernel keeps its stack guard gap below the mapping, so the guest
    // sees a stack like the one the kernel builds (musl finds the main thread's stack size
    // by probing downwards with mremap until it reaches unmapped memory).
    let base = mmap(0, STACK_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_GROWSDOWN | MAP_STACK, -1, 0);
    if is_err(base) {
        return Err(format!("cannot allocate the guest stack ({base})"));
    }
    let top = base as u64 + STACK_SIZE;
    let mut sp = top - 16;

    let push_bytes = |sp: &mut u64, b: &[u8]| -> u64 {
        *sp -= b.len() as u64;
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), *sp as *mut u8, b.len()) };
        *sp
    };
    let cstr = |sp: &mut u64, s: &str| -> u64 {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        push_bytes(sp, &v)
    };
    let execfn_p = cstr(&mut sp, execfn);
    let env_p: Vec<u64> = envs.iter().rev().map(|e| cstr(&mut sp, e)).collect::<Vec<_>>().into_iter().rev().collect();
    let arg_p: Vec<u64> = args.iter().rev().map(|a| cstr(&mut sp, a)).collect::<Vec<_>>().into_iter().rev().collect();
    let platform_p = cstr(&mut sp, "aarch64");
    let mut rnd = [0u8; 16];
    getrandom(&mut rnd);
    sp &= !15;
    sp -= 16;
    unsafe { std::ptr::copy_nonoverlapping(rnd.as_ptr(), sp as *mut u8, 16) };
    let random_p = sp;

    let uid = unsafe { syscall6(nr::GETUID, 0, 0, 0, 0, 0, 0) } as u64;
    let euid = unsafe { syscall6(nr::GETEUID, 0, 0, 0, 0, 0, 0) } as u64;
    let gid = unsafe { syscall6(nr::GETGID, 0, 0, 0, 0, 0, 0) } as u64;
    let egid = unsafe { syscall6(nr::GETEGID, 0, 0, 0, 0, 0, 0) } as u64;
    let auxv: Vec<(u64, u64)> = vec![
        (at::PHDR, ld.phdr),
        (at::PHENT, 56),
        (at::PHNUM, ld.elf.phnum as u64),
        (at::PAGESZ, PAGE),
        (at::BASE, interp_base),
        (at::FLAGS, 0),
        (at::ENTRY, ld.entry),
        (at::UID, uid),
        (at::EUID, euid),
        (at::GID, gid),
        (at::EGID, egid),
        (at::PLATFORM, platform_p),
        (at::HWCAP, GUEST_HWCAP),
        (at::CLKTCK, 100),
        (at::SECURE, 0),
        (at::RANDOM, random_p),
        (at::HWCAP2, GUEST_HWCAP2),
        (at::EXECFN, execfn_p),
        (at::NULL, 0),
    ];
    let words = 1 + arg_p.len() + 1 + env_p.len() + 1 + 2 * auxv.len();
    sp -= 8 * words as u64;
    sp &= !15;
    let mut v: Vec<u64> = Vec::with_capacity(words);
    v.push(args.len() as u64);
    v.extend(&arg_p);
    v.push(0);
    v.extend(&env_p);
    v.push(0);
    for (k, val) in auxv {
        v.push(k);
        v.push(val);
    }
    unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), sp as *mut u64, v.len()) };
    Ok(sp)
}
