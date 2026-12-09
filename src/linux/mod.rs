//! The runtime on riscv64 Linux: load the guest, run one dispatch loop per guest thread.

pub mod cache;
pub mod loader;
pub mod prof;
pub mod rt;
pub mod seccomp;
pub mod signal;
pub mod sys;
pub mod syscall;
pub mod tcache;

use crate::a64::decode::group_name;
use crate::state::{exit, CpuState};
use cache::{CodeCache, EPOCH};
use rt::{page_down, page_up, shared, Thread, FAST_BITS};
use std::sync::atomic::Ordering;
use sys::*;

extern "C" {
    static __ehdr_start: u8;
    static _end: u8;
}

/// Run translated code through the entry trampoline (`translate::emit_trampoline`), which
/// saves the host's callee-saved registers and records the host SP in `state.host_sp`, so a
/// signal handler can abandon the block (`cache::ABANDON_SAVE` / `ABANDON_NOSAVE`).
unsafe fn enter(st: *mut CpuState, pc: u64, code: u64) -> u64 {
    let f: unsafe extern "C" fn(*mut CpuState, u64, u64) -> u64 = std::mem::transmute(cache::ENTER.load(Ordering::Relaxed) as usize);
    f(st, pc, code)
}

fn rdtime() -> u64 {
    let t: u64;
    unsafe { core::arch::asm!("rdtime {0}", out(reg) t) };
    t
}

pub fn print_stats() {
    let sh = shared();
    let top = crate::a64::simd::profile_top(usize::MAX);
    if !top.is_empty() {
        let total: u64 = top.iter().map(|x| x.1).sum();
        crate::rtlog!("[a64rv] interpreted (SIMD/FP) instructions executed: {total} ({} encodings); the most executed:", top.len());
        for &(w, n) in top.iter().take(if std::env::var("A64RV_STATS_ALL").is_ok() { usize::MAX } else { 40 }) {
            crate::rtlog!("[a64rv]   {n:10}  {w:08x}  {}", group_name(w));
        }
    }
    let g = sh.lock();
    for (path, blocks) in g.module_counts() {
        if blocks > 0 {
            crate::rtlog!("[a64rv]   {blocks:6} blocks in {path}");
        }
    }
    let freq = timebase_frequency().max(1);
    crate::rtlog!("[a64rv] time translating {} ms, inserting {} ms", g.t_translate * 1000 / freq, g.t_insert * 1000 / freq);
    crate::rtlog!(
        "[a64rv] persistent cache {}: {} files mapped, {} blocks used from it, {} blocks saved; misses: {} no cache for the module, {} not cached, {} mapped differently",
        tcache::settings().dir.as_deref().unwrap_or("off"),
        g.n_cache_files,
        g.n_cache_blocks,
        g.n_saved,
        g.cache_miss[0],
        g.cache_miss[1],
        g.cache_miss[2]
    );
    crate::rtlog!(
        "[a64rv] blocks translated {}, guest instructions translated {}, dispatches {} (from exit stubs {}, indirect branches {}), syscalls {}, code {} KiB, invalidated {}, code-page write faults {}",
        g.n_translated,
        g.n_guest_insns,
        sh.n_dispatch.load(Ordering::Relaxed),
        sh.n_stub_exits.load(Ordering::Relaxed),
        sh.n_indirect_exits.load(Ordering::Relaxed),
        sh.n_syscalls.load(Ordering::Relaxed),
        g.cache.code_bytes() / 1024,
        g.cache.n_invalidated,
        g.n_smc_faults
    );
}

/// The guest page holding `mov x8, #139; svc #0` (rt_sigreturn), used as the return address
/// of signal handlers registered without SA_RESTORER.
fn make_sigtramp() -> u64 {
    let r = mmap(0, PAGE_SZ, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if is_err(r) {
        return 0;
    }
    unsafe {
        (r as *mut u32).write(0xd280_1168);
        (r as *mut u32).add(1).write(0xd400_0001);
    }
    mprotect(r as u64, PAGE_SZ, PROT_READ);
    r as u64
}
const PAGE_SZ: u64 = 4096;

/// clone with CLONE_VM: a new host thread runs the guest thread with its own state.
pub fn spawn_thread(parent: &mut Thread, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64 {
    let mut st = parent.st.clone();
    st.x[0] = 0;
    if stack != 0 {
        st.x[31] = stack;
    }
    if flags & 0x80000 != 0 {
        st.tpidr = tls;
    }
    st.interrupt = 0;
    st.last_exit = 0;
    st.excl_addr = u64::MAX;
    let mask = parent.sig.mask;
    let (tx, rx) = std::sync::mpsc::sync_channel::<u64>(1);
    let st = Box::new(st);
    let r = std::thread::Builder::new().stack_size(2 << 20).spawn(move || {
        let tid = rt::gettid();
        unsafe {
            if flags & syscall::CLONE_PARENT_SETTID != 0 && ptid != 0 {
                (ptid as *mut u32).write(tid as u32);
            }
            if flags & syscall::CLONE_CHILD_SETTID != 0 && ctid != 0 {
                (ctid as *mut u32).write(tid as u32);
            }
            if flags & syscall::CLONE_CHILD_CLEARTID != 0 {
                // the kernel clears the guest's word and wakes its futex when this thread exits
                syscall6(96, ctid, 0, 0, 0, 0, 0); // set_tid_address
            }
        }
        signal::set_host_mask(mask);
        signal::write_frm_from_fpcr(st.fpcr);
        let mut th = Thread::new(*st, tid, mask);
        shared().n_threads.fetch_add(1, Ordering::AcqRel);
        let _ = tx.send(tid);
        run(&mut th);
    });
    if r.is_err() {
        return -11; // EAGAIN
    }
    let tid = rx.recv().unwrap_or(0);
    if shared().cfg.strace {
        crate::rtlog!("[a64rv] {} clone: new thread {tid}", parent.tid);
    }
    tid as i64
}

fn usage() -> ! {
    crate::rtlog!("usage: a64rv [options] <aarch64-program> [args...]");
    crate::rtlog!("  -0 <argv0>   set the guest's argv[0]");
    crate::rtlog!("  -L <dir>     AArch64 root for the dynamic linker and libraries (also A64RV_SYSROOT)");
    crate::rtlog!("  --strace     print guest system calls (also A64RV_STRACE=1)");
    crate::rtlog!("  --trace      print each translated block (also A64RV_TRACE=1; 2 = every block run)");
    crate::rtlog!("  --stats      print translation statistics at exit (also A64RV_STATS=1)");
    crate::rtlog!("a64rv --pretranslate [--force] <file|dir>...   translate AArch64 ELF files into the cache");
    crate::rtlog!("  A64RV_CACHE=<dir>|off  persistent translation cache (default ~/.cache/a64rv)");
    crate::rtlog!("  A64RV_FAULTLOG=1  report each fault handed to the program's own signal handler");
    std::process::exit(2);
}

fn timebase_frequency() -> u64 {
    if let Ok(b) = std::fs::read("/proc/device-tree/cpus/timebase-frequency") {
        if b.len() >= 4 {
            return u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
        }
    }
    10_000_000
}

/// The translator's own executable (readlink /proc/self/exe).
fn self_exe() -> String {
    std::fs::read_link("/proc/self/exe").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// AT_FLAGS from the translator's own auxv (bit 0: binfmt_misc preserved argv[0], flag P).
fn own_at_flags() -> u64 {
    let Ok(b) = std::fs::read("/proc/self/auxv") else { return 0 };
    for e in b.chunks_exact(16) {
        let k = u64::from_le_bytes(e[0..8].try_into().unwrap());
        if k == 8 {
            return u64::from_le_bytes(e[8..16].try_into().unwrap());
        }
    }
    0
}

/// How the translator was started (see docs/usage.md, "Running"):
/// - `a64rv [options] prog args...`, the usual way;
/// - re-executed by a guest's execve: `a64rv --a64rv-exec [options] prog args...`;
/// - by binfmt_misc with the P flag (AT_FLAGS bit 0): `a64rv fullpath argv0 args...`;
/// - as a launcher: this executable is a copy of a64rv named, say, `claude`, and the
///   AArch64 program is next to it as `claude.arm64`. Its argv is the guest's, argv[0]
///   included (so `exec -a name claude` works from a native shell), and the guest's
///   /proc/self/exe is the launcher, so programs that re-execute themselves come back
///   through it. `<name>.env` next to it (KEY=VALUE lines) adds to the program's environment.
struct Start {
    args: Vec<String>,
    prog: String,
    argv0: Option<String>,
    sysroot: Option<String>,
    trace: u32,
    strace: bool,
    stats: bool,
    /// The guest's /proc/self/exe when it is not the program itself (launcher mode).
    self_path: Option<String>,
}

fn parse_start() -> Start {
    let env_on = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty() && v != "0");
    let mut st = Start {
        args: std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect(),
        prog: String::new(),
        argv0: None,
        sysroot: std::env::var("A64RV_SYSROOT").ok().filter(|v| !v.is_empty()),
        trace: env_on("A64RV_TRACE").and_then(|v| v.parse().ok()).unwrap_or(0),
        strace: env_on("A64RV_STRACE").is_some(),
        stats: env_on("A64RV_STATS").is_some(),
        self_path: None,
    };
    let me = self_exe();
    let reexec = st.args.get(1).map(|a| a == "--a64rv-exec").unwrap_or(false);
    let launcher = format!("{me}.arm64");
    if !reexec && own_at_flags() & 1 != 0 && st.args.len() >= 3 {
        // binfmt_misc with P: [a64rv, fullpath, argv0, args...]
        st.args.remove(0);
        st.prog = st.args.remove(0);
    } else if !reexec && !me.is_empty() && std::path::Path::new(&launcher).is_file() {
        st.prog = launcher;
        st.self_path = Some(me.clone());
        // <launcher>.env: KEY=VALUE lines for the program's environment (where not set
        // already), e.g. DISABLE_AUTOUPDATER=1 for Claude Code
        if let Ok(text) = std::fs::read_to_string(format!("{me}.env")) {
            for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                if let Some((k, v)) = line.split_once('=') {
                    if !k.is_empty() && std::env::var_os(k).is_none() {
                        std::env::set_var(k, v);
                    }
                }
            }
        }
    } else {
        st.args.remove(0);
        if reexec {
            st.args.remove(0);
        }
        while let Some(a) = st.args.first().cloned() {
            match a.as_str() {
                "--strace" => st.strace = true,
                "--trace" => st.trace = st.trace.max(1),
                "--stats" => st.stats = true,
                "-L" | "--sysroot" => {
                    st.args.remove(0);
                    if st.args.is_empty() {
                        usage();
                    }
                    st.sysroot = Some(st.args[0].trim_end_matches('/').to_string());
                }
                "-0" => {
                    st.args.remove(0);
                    if st.args.is_empty() {
                        usage();
                    }
                    st.argv0 = Some(st.args[0].clone());
                }
                "-h" | "--help" => usage(),
                _ => break,
            }
            st.args.remove(0);
        }
        if st.args.is_empty() {
            usage();
        }
        st.prog = st.args[0].clone();
        if let Some(a0) = st.argv0.take() {
            st.args[0] = a0;
        }
    }
    // Default root: `sysroot` next to the translator's executable.
    if st.sysroot.is_none() {
        if let Some(dir) = std::path::Path::new(&me).parent() {
            let d = dir.join("sysroot");
            if d.is_dir() {
                st.sysroot = Some(d.to_string_lossy().into_owned());
            }
        }
    }
    st
}

pub fn main() {
    sys::init_log_fd();
    {
        let a: Vec<String> = std::env::args().collect();
        if a.get(1).map(|x| x == "--pretranslate").unwrap_or(false) {
            std::process::exit(tcache::pretranslate_main(&a[2..]));
        }
    }
    let env_on = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty() && v != "0");
    let Start { args, mut prog, argv0: _, sysroot, trace, strace, stats, self_path } = parse_start();
    // A program given by absolute path that is not an AArch64 program on the host is looked up in the
    // sysroot (a64rv -L sysroot /bin/ls).
    if let Some(root) = &sysroot {
        if prog.starts_with('/') && !syscall::is_a64_elf(&prog) {
            let cand = format!("{root}{prog}");
            if syscall::is_a64_elf(&cand) {
                prog = cand;
            }
        }
    }
    let exe_path = std::fs::canonicalize(&prog).map(|p| p.to_string_lossy().into_owned()).unwrap_or(prog.clone());

    let ld = match loader::load_elf(&prog) {
        Ok(l) => l,
        Err(e) => {
            crate::rtlog!("a64rv: {e}");
            std::process::exit(126);
        }
    };
    // Dynamically linked: load the program interpreter (ld-linux-aarch64.so.1) from the sysroot.
    let interp = match &ld.elf.interp {
        None => None,
        Some(ip) => {
            let path = match &sysroot {
                Some(root) => format!("{root}{ip}"),
                None => ip.clone(),
            };
            match loader::load_elf(&path) {
                Ok(l) => {
                    let real = std::fs::canonicalize(&path).map(|p| p.to_string_lossy().into_owned()).unwrap_or(path);
                    Some((l, real))
                }
                Err(e) => {
                    crate::rtlog!("a64rv: {prog} needs the dynamic linker {ip}: {e}");
                    if sysroot.is_none() {
                        crate::rtlog!("a64rv: give an AArch64 root with -L <dir> or A64RV_SYSROOT");
                    }
                    std::process::exit(126);
                }
            }
        }
    };
    // A64RV_* settings are not passed on, except the root (for launchers and translators
    // the guest's native children start).
    // (A64RV_INHERIT=1 passes them all on, e.g. A64RV_STRACE for programs that execute
    // helpers)
    let inherit = std::env::var_os("A64RV_INHERIT").is_some();
    let mut envs: Vec<String> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .filter(|(k, _)| (!k.starts_with("A64RV_") || inherit) && k != seccomp::ENV)
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    if let Some(root) = sysroot.as_ref().filter(|_| !inherit) {
        envs.push(format!("A64RV_SYSROOT={root}"));
    }
    for k in ["A64RV_CACHE", "A64RV_CACHE_MAX", "A64RV_CACHE_SYNC"].iter().filter(|_| !inherit) {
        if let Some(v) = std::env::var_os(k) {
            envs.push(format!("{k}={}", v.to_string_lossy()));
        }
    }
    let interp_base = interp.as_ref().map(|i| i.0.bias).unwrap_or(0);
    let sp = match loader::setup_stack(&ld, interp_base, self_path.as_deref().unwrap_or(&prog), &args, &envs) {
        Ok(sp) => sp,
        Err(e) => {
            crate::rtlog!("a64rv: {e}");
            std::process::exit(126);
        }
    };
    let cache = match CodeCache::new() {
        Ok(c) => c,
        Err(e) => {
            crate::rtlog!("a64rv: {e}");
            std::process::exit(126);
        }
    };
    tcache::VERBOSE.store(stats, Ordering::Relaxed);
    // seccomp filters of the guest that executed this program
    seccomp::from_env();
    let host_image = unsafe { (&__ehdr_start as *const u8 as u64, page_up(&_end as *const u8 as u64)) };
    let sigtramp = make_sigtramp();
    let cfg = rt::Config {
        sysroot,
        self_path: self_path.clone().unwrap_or_else(|| exe_path.clone()),
        exe_path: exe_path.clone(),
        trace,
        strace,
        stats,
        chain: env_on("A64RV_NOCHAIN").is_none(),
        host_image,
        code_range: cache.range(),
        sigtramp,
    };
    let mut inner = rt::Inner {
        cache,
        exec: Vec::new(),
        modules: Vec::new(),
        brk_start: ld.brk,
        brk_cur: ld.brk,
        protected: Default::default(),
        smc_open: Default::default(),
        n_translated: 0,
        n_guest_insns: 0,
        n_smc_faults: 0,
        t_translate: 0,
        t_insert: 0,
        files: Vec::new(),
        global_safe: 0,
        persist_from: 0,
        n_cache_blocks: 0,
        n_cache_files: 0,
        n_saved: 0,
        cache_miss: [0; 3],
    };
    for &(s, e, off) in &ld.exec {
        inner.add_exec(s, e - s, false);
        inner.add_module(exe_path.clone(), s, e, off, Some(&exe_path));
    }
    if let Some(il) = &interp {
        for &(s, e, off) in &il.0.exec {
            inner.add_exec(s, e - s, false);
            inner.add_module(il.1.clone(), s, e, off, Some(&il.1));
        }
    }
    if sigtramp != 0 {
        inner.add_exec(sigtramp, PAGE_SZ, false);
    }
    let index = inner.cache.index;
    rt::init(cfg, inner, index);
    if stats {
        crate::a64::simd::PROFILE.store(true, Ordering::Relaxed);
    }
    if let Some(p) = env_on("A64RV_PROF") {
        prof::init(p);
    }
    if trace > 0 {
        crate::rtlog!("[a64rv] loaded {prog}: entry {:#x}, bias {:#x}, brk {:#x}, sp {sp:#x}", ld.entry, ld.bias, ld.brk);
    }

    let mut st = CpuState::new();
    st.x[31] = sp;
    st.pc = interp.as_ref().map(|i| i.0.entry).unwrap_or(ld.entry);
    st.cntfrq = timebase_frequency();
    st.h_simd = crate::a64::simd::helper as unsafe extern "C" fn(*mut CpuState, u32, u64) -> *mut CpuState as usize as u64;
    // the guest starts with the signal mask it inherited
    let mut mask = 0u64;
    unsafe { syscall6(135, 0, 0, &mut mask as *mut u64 as u64, 8, 0, 0) };
    let mut th = Thread::new(st, rt::gettid(), mask);
    signal::init();
    run(&mut th);
}

/// Code was written (possibly by another hart) since this thread last synchronized its
/// instruction fetch: fence.i.
fn sync_code(th: &mut Thread) {
    let g = cache::CODE_GEN.load(Ordering::Acquire);
    if th.code_gen != g {
        unsafe { core::arch::asm!("fence.i") };
        th.code_gen = g;
    }
}

/// Look up (or translate) the block at `pc`, and link the exit stub the thread just left
/// through to it.
fn find_block(th: &mut Thread, pc: u64, link_site: Option<u64>) -> u64 {
    let sh = shared();
    let epoch = EPOCH.load(Ordering::Acquire);
    if th.epoch != epoch {
        for e in th.fast.iter_mut() {
            *e = [u64::MAX, 0];
        }
        th.epoch = epoch;
    }
    let slot = ((pc >> 2) as usize) & ((1 << FAST_BITS) - 1);
    let [k, h] = th.fast[slot];
    let b = th.fast_block[slot];
    if k == pc && link_site.is_none() {
        sync_code(th);
        return h;
    }
    let mut g = sh.lock();
    let mut new_code = None;
    let (host, block) = if k == pc {
        (h, b)
    } else if let Some(x) = g.cache.lookup(pc) {
        x
    } else if let Some(x) = g.from_cache(pc) {
        x
    } else {
        let Some(range) = g.exec_at(pc).filter(|_| pc & 3 == 0) else {
            drop(g);
            crate::rtlog!("a64rv: guest jumped to {pc:#x}, which is not executable guest code");
            exit_group(128 + 11);
        };
        let exec = &g.exec;
        // (a translation that looked outside executable memory depends on this process's
        // layout: it is not saved in the persistent cache)
        let outside = std::cell::Cell::new(false);
        let fetch = |a: u64| -> Option<u32> {
            if exec.iter().any(|r| a >= r.start && a + 4 <= r.end) {
                Some(unsafe { (a as *const u32).read() })
            } else {
                outside.set(true);
                None
            }
        };
        // (the time CSR traps to the firmware on the U74: read it only for --stats)
        let timed = sh.cfg.stats;
        let t0 = if timed { rdtime() } else { 0 };
        // (guest-writable code: no assumptions about the code at branch targets)
        th.tr.lookahead = !range.writable;
        let ok = th.tr.translate(pc, &fetch);
        assert!(ok, "fetch checked above");
        let t1 = if timed { rdtime() } else { 0 };
        let n = th.tr.n_insns as u64;
        if sh.cfg.trace > 0 {
            crate::rtlog!("[a64rv] translate {pc:#x}: {n} insns -> {} host insns", th.tr.code().len());
        }
        g.n_translated += 1;
        g.n_guest_insns += n;
        let module = g.module_of(pc);
        let mut flags = 0;
        let mut file = None;
        if let Some((m, off)) = module {
            let md = &mut g.modules[m as usize];
            md.blocks += 1;
            if md.file != u32::MAX {
                file = Some((md.file, off));
                let (lo, hi) = (pc - th.tr.fetch_lo as u64, pc + th.tr.fetch_hi as u64);
                if !range.writable && !outside.get() && lo >= md.start && hi <= md.end && th.tr.fetch_lo < 65536 && th.tr.fetch_hi < 65536 {
                    flags = cache::B_CACHEABLE;
                }
            }
        }
        let fetch = (th.tr.fetch_lo.min(65535) << 16) | th.tr.fetch_hi.min(65535);
        let x = g.cache.insert(pc, th.tr.code(), th.tr.n_insns, &th.tr.map, &th.tr.sites, file, flags, fetch);
        new_code = Some((x.0, x.0 + 4 * th.tr.code().len() as u64));
        let t2 = if timed { rdtime() } else { 0 };
        g.t_translate += t1 - t0;
        g.t_insert += t2 - t1;
        if range.writable {
            // guest-writable code (a JIT): catch writes to the pages we translated from
            let mut p = page_down(pc);
            while p < pc + 4 * n {
                if g.protected.insert(p) {
                    g.smc_open.remove(&p);
                    mprotect(p, rt::PAGE, PROT_READ);
                }
                p += rt::PAGE;
            }
        }
        x
    };
    let mut stale = false;
    if let Some(site) = link_site {
        if sh.cfg.chain {
            // Another thread may run the stub's block and take the new link without passing
            // through the dispatcher (which fences): if the target was written since the
            // last global flush, that hart's instruction cache may hold stale lines for it
            // (prefetched beyond the code that was there before). Flush all harts first.
            if block >= g.global_safe && sh.n_threads.load(Ordering::Relaxed) > 1 {
                flush_icache(0, 0);
                g.global_safe = g.cache.index.len();
            }
            stale = g.cache.link(site, block);
        }
    }
    if let Some((s, e)) = new_code {
        // One instruction cache flush per new block (and the link to it). Code is only
        // written under the lock, so this hart's fence.i covers everything written so far.
        th.code_gen = cache::flush_local(s, e);
    }
    th.fast[slot] = [pc, host];
    th.fast_block[slot] = block;
    drop(g);
    if stale {
        unsafe { core::arch::asm!("fence.i") };
    }
    sync_code(th);
    host
}

fn run(th: &mut Thread) -> ! {
    rt::set_current(th);
    let sh = shared();
    let mut link_site: Option<u64> = None;
    loop {
        th.st.interrupt = 0;
        if signal::deliverable(th) {
            signal::deliver(th);
            link_site = None;
        }
        let pc = th.st.pc;
        let host = find_block(th, pc, link_site.take());
        if sh.cfg.trace > 1 {
            crate::rtlog!("[a64rv] {} run {pc:#x}", th.tid);
        }
        if sh.cfg.stats {
            sh.n_dispatch.fetch_add(1, Ordering::Relaxed);
        }
        th.st.last_exit = 0;
        th.in_guest.store(true, Ordering::Release);
        let r = unsafe { enter(&mut th.st, pc, host) };
        th.in_guest.store(false, Ordering::Release);
        match r {
            exit::BRANCH => {
                if th.st.last_exit != 0 {
                    // last_exit is the stub's auipc, 8 bytes after its link word
                    link_site = Some(th.st.last_exit - 8);
                }
                if sh.cfg.stats {
                    let c = if th.st.last_exit != 0 { &sh.n_stub_exits } else { &sh.n_indirect_exits };
                    c.fetch_add(1, Ordering::Relaxed);
                }
            }
            exit::SVC => syscall::handle(th),
            exit::SIGNAL => {}
            exit::SYNC => {
                // IC IVAU: drop translations of the cache line
                let a = th.st.exit_info & !63;
                if sh.lock().cache.invalidate(a, a + 64) > 0 {
                    rt::interrupt_all();
                }
            }
            exit::UNDEF | exit::BRK => {
                let (sig, code) = if r == exit::UNDEF { (signal::SIGILL, 1) } else { (signal::SIGTRAP, 1) };
                if signal::has_handler(sig) && th.sig.mask & signal::bit(sig) == 0 {
                    signal::raise_sync(th, sig, code, th.st.pc);
                    continue;
                }
                if r == exit::UNDEF {
                    let w = th.st.exit_info as u32;
                    crate::rtlog!("a64rv: unsupported instruction at pc {:#x}: {w:08x} ({}); stopping", th.st.pc, group_name(w));
                } else {
                    crate::rtlog!("a64rv: BRK #{:#x} at pc {:#x} (trap); stopping", th.st.exit_info, th.st.pc);
                }
                if sh.cfg.stats {
                    print_stats();
                }
                exit_group(128 + sig as i32);
            }
            _ => {
                crate::rtlog!("a64rv: internal error: bad block exit {r}");
                exit_group(127);
            }
        }
    }
}
