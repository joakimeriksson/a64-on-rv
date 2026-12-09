//! Runtime state: what all guest threads share (behind one lock) and what each has.
//!
//! Lock rule: the shared lock is never held while guest memory is written by the runtime
//! (a write to a write-protected code page would fault into a handler that needs the lock).

use super::cache::{CodeCache, Region};
use super::sys::*;
use crate::state::CpuState;
use std::cell::{Cell, UnsafeCell};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

pub const PAGE: u64 = 4096;

pub fn page_up(v: u64) -> u64 {
    (v + PAGE - 1) & !(PAGE - 1)
}
pub fn page_down(v: u64) -> u64 {
    v & !(PAGE - 1)
}

pub struct Config {
    pub sysroot: Option<String>,
    /// The guest program (canonical path).
    pub exe_path: String,
    /// What the guest's /proc/self/exe is: the program, or the launcher that started it.
    pub self_path: String,
    pub trace: u32,
    pub strace: bool,
    pub stats: bool,
    pub chain: bool,
    pub host_image: (u64, u64),
    pub code_range: (u64, u64),
    /// Guest address of `mov x8, #139; svc #0`, the return address of signal handlers
    /// registered without SA_RESTORER.
    pub sigtramp: u64,
}

/// A file-backed executable mapping (see docs/design.md, "Modules").
pub struct Module {
    pub path: String,
    pub start: u64,
    pub end: u64,
    pub file_off: u64,
    pub blocks: u64,
    /// Its file in `Inner::files` (u32::MAX: none)
    pub file: u32,
    /// Persistent-cache files mapped for it
    pub caches: Vec<&'static super::tcache::Loaded>,
}

/// A module file: its identity in the persistent cache, and its cache files as mapped (one
/// group per distinct placement of overlapping file ranges).
pub struct FileInfo {
    pub ident: Option<super::tcache::Ident>,
    pub loaded: Vec<Vec<&'static super::tcache::Loaded>>,
}

#[derive(Clone, Copy)]
pub struct ExecRange {
    pub start: u64,
    pub end: u64,
    /// The guest may also write it (a JIT's RWX memory): translated pages get
    /// write-protected.
    pub writable: bool,
}

pub struct Inner {
    pub cache: CodeCache,
    pub exec: Vec<ExecRange>,
    pub modules: Vec<Module>,
    pub brk_start: u64,
    pub brk_cur: u64,
    /// Guest-writable pages holding translated code, made read-only on the host.
    pub protected: HashSet<u64>,
    /// Pages `unprotect` made writable again (and nothing has changed their protection since):
    /// a write fault on one of them is another thread's that raced with the unprotect, and
    /// is retried rather than passed to the guest.
    pub smc_open: HashSet<u64>,
    pub n_translated: u64,
    pub n_guest_insns: u64,
    pub n_smc_faults: u64,
    /// Time spent translating (decode + translate) and inserting, in timer ticks (--stats).
    pub t_translate: u64,
    pub t_insert: u64,
    pub files: Vec<FileInfo>,
    /// Blocks numbered below this were written before the last flush of every hart's
    /// instruction cache (links to younger blocks need one when other threads run).
    pub global_safe: usize,
    /// Blocks numbered from here on were translated by this process (and not saved yet).
    pub persist_from: usize,
    /// Blocks taken from the persistent cache, cache files mapped, blocks saved.
    pub n_cache_blocks: u64,
    pub n_cache_files: u64,
    pub n_saved: u64,
    /// Lookups the cache could not answer: module without cache files, block not cached,
    /// block's bytes not mapped as when it was translated.
    pub cache_miss: [u64; 3],
}

pub struct Shared {
    pub cfg: Config,
    /// The block index, readable without the lock (signal handlers).
    pub index: &'static super::cache::BlockIndex,
    inner: Mutex<Inner>,
    /// tid of the lock holder (0 = none), for the signal handler's deadlock check
    owner: AtomicU64,
    pub n_dispatch: AtomicU64,
    /// Exits through an unlinked stub, and through an indirect branch (--stats).
    pub n_stub_exits: AtomicU64,
    pub n_indirect_exits: AtomicU64,
    pub n_syscalls: AtomicU64,
    pub n_threads: AtomicU64,
    pub pid: AtomicU64,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub fn shared() -> &'static Shared {
    SHARED.get().expect("runtime not initialized")
}

pub fn init(cfg: Config, inner: Inner, index: &'static super::cache::BlockIndex) {
    let pid = unsafe { syscall6(nr::GETPID, 0, 0, 0, 0, 0, 0) } as u64;
    let _ = SHARED.set(Shared {
        cfg,
        index,
        inner: Mutex::new(inner),
        owner: AtomicU64::new(0),
        n_dispatch: AtomicU64::new(0),
        n_stub_exits: AtomicU64::new(0),
        n_indirect_exits: AtomicU64::new(0),
        n_syscalls: AtomicU64::new(0),
        n_threads: AtomicU64::new(1),
        pid: AtomicU64::new(pid),
    });
}

pub fn gettid() -> u64 {
    unsafe { syscall6(178, 0, 0, 0, 0, 0, 0) as u64 }
}

pub struct Guard<'a> {
    g: MutexGuard<'a, Inner>,
    owner: &'a AtomicU64,
}
impl std::ops::Deref for Guard<'_> {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.g
    }
}
impl std::ops::DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut Inner {
        &mut self.g
    }
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.owner.store(0, Ordering::Release);
    }
}

impl Shared {
    pub fn lock(&self) -> Guard<'_> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.owner.store(current_tid(), Ordering::Release);
        Guard { g, owner: &self.owner }
    }

    /// Does the calling thread hold the lock?
    pub fn held_by_me(&self) -> bool {
        let t = current_tid();
        t != 0 && self.owner.load(Ordering::Acquire) == t
    }
}

impl Inner {
    pub fn brk(&mut self, new: u64) -> u64 {
        if new < self.brk_start {
            return self.brk_cur;
        }
        let old_top = page_up(self.brk_cur);
        let new_top = page_up(new);
        if new_top > old_top {
            let r = mmap(old_top, new_top - old_top, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
            if is_err(r) || r as u64 != old_top {
                if !is_err(r) {
                    munmap(r as u64, new_top - old_top);
                }
                return self.brk_cur;
            }
        } else if new_top < old_top {
            munmap(new_top, old_top - new_top);
        }
        self.brk_cur = new;
        new
    }

    pub fn add_exec(&mut self, start: u64, len: u64, writable: bool) {
        self.exec.push(ExecRange { start, end: start + page_up(len), writable });
    }

    /// A file-backed executable mapping. `file` names the file for the persistent cache
    /// (a path or /proc/self/fd/N), whose files for it are mapped.
    pub fn add_module(&mut self, path: String, start: u64, end: u64, file_off: u64, file: Option<&str>) {
        self.modules.retain(|m| m.end <= start || m.start >= end);
        let ident = file.and_then(super::tcache::ident);
        let (fid, caches) = match ident {
            None => (u32::MAX, Vec::new()),
            Some(id) => {
                let fid = match self.files.iter().position(|f| f.ident.as_ref().map(|i| i.key) == Some(id.key)) {
                    Some(k) => k,
                    None => {
                        self.files.push(FileInfo { ident: Some(id.clone()), loaded: Vec::new() });
                        self.files.len() - 1
                    }
                };
                // The file's cache files are mapped once for all placements that do not
                // overlap (the segments of one file), again for a placement of the same
                // bytes at another address (a program that maps its own code a second
                // time): the signal handler maps cached code back to the guest by file
                // offset, which has to be unambiguous within one mapping.
                let (lo, hi, delta) = (file_off, file_off + (end - start), start.wrapping_sub(file_off));
                let group = self.files[fid].loaded.iter().position(|g| !g.iter().any(|c| c.placed_elsewhere(lo, hi, delta)));
                let l = match group {
                    Some(k) => self.files[fid].loaded[k].clone(),
                    None if self.files[fid].loaded.len() < 4 => {
                        let cache = &mut self.cache;
                        let l = super::tcache::load(&id, &mut |len| cache.reserve(len));
                        if !l.is_empty() {
                            let (s, e) = (l[0].host_range().0, l[l.len() - 1].host_range().1);
                            super::cache::flush_local(s, e);
                            self.n_cache_files += l.len() as u64;
                        }
                        self.files[fid].loaded.push(l.clone());
                        l
                    }
                    None => Vec::new(),
                };
                for c in &l {
                    c.place(lo, hi, delta);
                }
                (fid as u32, l)
            }
        };
        if std::env::var_os("A64RV_CACHE_DEBUG").is_some() {
            crate::rtlog!("[a64rv] module {path} {start:#x}..{end:#x} at file offset {file_off:#x}: {} cache files", caches.len());
        }
        self.modules.push(Module { path, start, end, file_off, blocks: 0, file: fid, caches });
    }

    pub fn module_of(&self, pc: u64) -> Option<(u32, u64)> {
        self.modules
            .iter()
            .position(|m| pc >= m.start && pc < m.end)
            .map(|k| (k as u32, pc - self.modules[k].start + self.modules[k].file_off))
    }

    /// The block at `pc` from the persistent cache, registered with the code cache:
    /// (host code, block number). Only for a block whose pages are inside its module and
    /// executable, as when it was translated.
    pub fn from_cache(&mut self, pc: u64) -> Option<(u64, usize)> {
        let m = self.modules.iter().position(|m| pc >= m.start && pc < m.end)?;
        let md = &self.modules[m];
        if md.caches.is_empty() {
            self.cache_miss[0] += 1;
            return None;
        }
        let off = pc - md.start + md.file_off;
        let Some(f) = md.caches.iter().find_map(|l| l.lookup(off)) else {
            self.cache_miss[1] += 1;
            return None;
        };
        // the bytes it was translated from are this module's and executable, as then
        let (lo, hi) = (pc - f.fetch_lo, pc + f.fetch_hi);
        if lo < md.start || hi > md.end || !self.exec.iter().any(|r| lo >= r.start && hi <= r.end && !r.writable) {
            self.cache_miss[2] += 1;
            return None;
        }
        let e = super::cache::IndexEntry {
            host_start: f.host,
            host_end: f.host + 4 * f.code_words as u64,
            guest_pc: pc,
            n_insns: f.n_insns as u64,
            map_ptr: f.map_ptr,
            map_len: f.map_len as u64,
            module: md.file as u64 + 1,
            module_off: off,
            sites_ptr: f.sites_ptr,
            sites_len: f.sites_len,
            flags: super::cache::B_CACHED,
            fetch: ((f.fetch_lo as u32) << 16) | f.fetch_hi as u32,
            _pad: 0,
        };
        self.modules[m].blocks += 1;
        self.n_cache_blocks += 1;
        Some(self.cache.insert_mapped(pc, e))
    }

    /// Save this process's new translations of module files to the persistent cache.
    /// Save this process's new translations of module files to the persistent cache. With
    /// `background` (at exit), a detached process (double fork) writes the files, so the
    /// program's exit does not wait for them.
    pub fn persist(&mut self, background: bool) {
        let n = self.cache.index.len();
        let from = self.persist_from.min(n);
        self.persist_from = n;
        let mut per_file: Vec<Vec<usize>> = (0..self.files.len()).map(|_| Vec::new()).collect();
        for k in from..n {
            let e = self.cache.index.get(k);
            if e.flags & super::cache::B_CACHEABLE != 0 && e.flags & (super::cache::B_DEAD | super::cache::B_CACHED) == 0 && e.module != 0 {
                if let Some(v) = per_file.get_mut(e.module as usize - 1) {
                    v.push(k);
                }
            }
        }
        let todo: Vec<(usize, Vec<usize>)> = per_file.into_iter().enumerate().filter(|(f, ks)| ks.len() >= super::tcache::MIN_NEW && self.files[*f].ident.is_some()).collect();
        if todo.is_empty() {
            return;
        }
        self.n_saved += todo.iter().map(|t| t.1.len() as u64).sum::<u64>();
        let stats = shared().cfg.stats;
        let write = |this: &Inner| {
            for (fid, ks) in &todo {
                let id = this.files[*fid].ident.as_ref().unwrap();
                let t = std::time::Instant::now();
                let blocks: Vec<_> = ks.iter().map(|&k| unsafe { super::tcache::block_src(this.cache.index.get(k)) }).collect();
                super::tcache::save(id, blocks, 0);
                if stats {
                    crate::rtlog!("[a64rv] cache: saved {} blocks of {} in {} ms", ks.len(), id.dir, t.elapsed().as_millis());
                }
            }
            super::tcache::evict();
        };
        if background && std::env::var_os("A64RV_CACHE_SYNC").is_none() {
            extern "C" {
                fn fork() -> i32; // the C library's: it keeps the allocator usable in the child
            }
            let pid = unsafe { fork() };
            if pid == 0 {
                if unsafe { fork() } == 0 {
                    // detached: no terminal signals, and no inherited descriptors (a pipe
                    // held open would keep the program's reader waiting)
                    unsafe {
                        syscall6(157, 0, 0, 0, 0, 0, 0); // setsid
                        syscall6(436, 0, u32::MAX as u64, 0, 0, 0, 0); // close_range
                    }
                    write(self);
                }
                exit_group(0);
            }
            if pid > 0 {
                let mut st = 0i32;
                unsafe { syscall6(260, pid as u64, &mut st as *mut i32 as u64, 0, 0, 0, 0) }; // wait4
                return;
            }
        }
        write(self);
    }

    pub fn module_counts(&self) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = Vec::new();
        for m in &self.modules {
            match v.iter_mut().find(|(p, _)| *p == m.path) {
                Some(e) => e.1 += m.blocks,
                None => v.push((m.path.clone(), m.blocks)),
            }
        }
        v
    }

    pub fn exec_at(&self, a: u64) -> Option<ExecRange> {
        self.exec.iter().copied().find(|r| a >= r.start && a + 4 <= r.end)
    }

    /// Is all of [start, start+len) inside one executable range?
    pub fn all_exec(&self, start: u64, len: u64) -> bool {
        let end = start + page_up(len);
        self.exec.iter().any(|r| start >= r.start && end <= r.end)
    }

    /// The range's contents or permissions changed: it is no longer (necessarily) the code
    /// that was translated. Drops translations, executable ranges, modules and write
    /// protection in it.
    pub fn forget(&mut self, start: u64, len: u64) {
        let end = start + page_up(len);
        let mut out = Vec::new();
        let mut hit = false;
        for &r in &self.exec {
            if r.start < end && r.end > start {
                hit = true;
                if r.start < start {
                    out.push(ExecRange { end: start, ..r });
                }
                if r.end > end {
                    out.push(ExecRange { start: end, ..r });
                }
            } else {
                out.push(r);
            }
        }
        self.exec = out;
        let mut mods = Vec::new();
        let mut unlinked = 0;
        for m in std::mem::take(&mut self.modules) {
            if m.end <= start || m.start >= end {
                mods.push(m);
                continue;
            }
            // this part of it goes: cached code must not jump into it any more (this run's
            // translations of it are dropped, so they are not saved either)
            // (a block starting up to a page before the range may have been translated
            // from bytes in it)
            let (lo, hi) = (start.max(m.start) - m.start + m.file_off, end.min(m.end) - m.start + m.file_off);
            for l in &m.caches {
                unlinked += l.unlink_into(lo.saturating_sub(PAGE), hi);
            }
            if m.start < start {
                mods.push(Module { path: m.path.clone(), start: m.start, end: start, file_off: m.file_off, blocks: m.blocks, file: m.file, caches: m.caches.clone() });
            }
            if m.end > end {
                mods.push(Module { path: m.path.clone(), start: end, end: m.end, file_off: m.file_off + (end - m.start), blocks: 0, file: m.file, caches: m.caches.clone() });
            }
        }
        self.modules = mods;
        if unlinked > 0 {
            super::cache::flush_local(0, 0);
            hit = true;
            interrupt_all();
        }
        if !self.protected.is_empty() {
            self.protected.retain(|&p| p < start || p >= end);
        }
        if !self.smc_open.is_empty() {
            self.smc_open.retain(|&p| p < start || p >= end);
        }
        if hit && self.cache.invalidate(start, end) > 0 {
            interrupt_all();
        }
    }

    /// A guest write hit a write-protected code page: drop its translations and let the
    /// write through. Also true for a page another thread unprotected after this write
    /// faulted (the write can be retried).
    pub fn unprotect(&mut self, page: u64) -> bool {
        if !self.protected.remove(&page) {
            return self.smc_open.contains(&page);
        }
        self.smc_open.insert(page);
        if self.cache.invalidate(page, page + PAGE) > 0 {
            interrupt_all();
        }
        mprotect(page, PAGE, PROT_READ | PROT_WRITE);
        self.n_smc_faults += 1;
        true
    }

    /// Unprotect every protected page (after a system call failed with EFAULT writing to one).
    pub fn unprotect_all(&mut self) -> bool {
        let pages: Vec<u64> = self.protected.iter().copied().collect();
        for &p in &pages {
            self.unprotect(p);
        }
        // (or another thread unprotected the page after the call failed)
        !pages.is_empty() || !self.smc_open.is_empty()
    }
}

/// Signal state of one guest thread.
pub struct ThreadSig {
    /// Guest signal mask (bit n-1 = signal n).
    pub mask: u64,
    /// Signals taken by the host handler, waiting for delivery to the guest.
    pub pending: AtomicU64,
    /// siginfo of each pending signal (128 bytes, same layout on both architectures).
    pub info: UnsafeCell<[[u8; 128]; 65]>,
    /// A synchronous signal taken in translated code (delivered first, never blocked).
    pub sync_sig: Cell<u32>,
    /// sigaltstack: sp, flags, size
    pub alt: (u64, u32, u64),
    /// Mask to restore after the handler of a signal delivered during rt_sigsuspend.
    pub restore_mask: Option<u64>,
}

/// One guest thread. `st` comes first: translated code gets a pointer to it.
#[repr(C)]
pub struct Thread {
    pub st: CpuState,
    pub tid: u64,
    /// Per-thread lookup table: (guest pc, host code), also used by translated code for
    /// indirect branches (`CpuState::fast_table`); `fast_block` has the block numbers.
    pub fast: Vec<[u64; 2]>,
    pub fast_block: Vec<usize>,
    pub epoch: u64,
    /// CODE_GEN when this thread last executed fence.i
    pub code_gen: u64,
    /// Reusable translation buffers.
    pub tr: crate::translate::Translator,
    /// Executing translated code (or the SIMD/FP helper it calls).
    pub in_guest: AtomicBool,
    pub sig: ThreadSig,
}

pub use crate::state::FAST_BITS;

impl Thread {
    pub fn new(st: CpuState, tid: u64, mask: u64) -> Box<Thread> {
        let mut t = Box::new(Thread {
            st,
            tid,
            fast: vec![[u64::MAX, 0]; 1 << FAST_BITS],
            fast_block: vec![0; 1 << FAST_BITS],
            epoch: u64::MAX,
            code_gen: 0,
            tr: crate::translate::Translator::new(),
            in_guest: AtomicBool::new(false),
            sig: ThreadSig {
                mask,
                pending: AtomicU64::new(0),
                info: UnsafeCell::new([[0; 128]; 65]),
                sync_sig: Cell::new(0),
                alt: (0, 2 /* SS_DISABLE */, 0),
                restore_mask: None,
            },
        });
        t.st.fast_table = t.fast.as_ptr() as u64;
        register(&mut t.st.interrupt);
        t
    }
}

/// Interrupt words of all guest threads (lock-free: the signal handler uses it).
static THREADS: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];
static N_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn register(interrupt: *mut u64) {
    let k = N_THREADS.fetch_add(1, Ordering::AcqRel);
    if k < THREADS.len() {
        THREADS[k].store(interrupt as u64, Ordering::Release);
    }
}

/// In a forked child: the calling thread is the only guest thread left.
pub fn forget_other_threads(interrupt: *mut u64) {
    let n = N_THREADS.load(Ordering::Acquire).min(THREADS.len());
    for t in &THREADS[..n] {
        t.store(0, Ordering::Release);
    }
    THREADS[0].store(interrupt as u64, Ordering::Release);
    N_THREADS.store(1, Ordering::Release);
}

/// Translations were dropped: make every thread leave translated code soon, so it clears
/// its lookup table (whose entries may point to dropped blocks). Threads are never freed.
pub fn interrupt_all() {
    let n = N_THREADS.load(Ordering::Acquire).min(THREADS.len());
    for t in &THREADS[..n] {
        let p = t.load(Ordering::Acquire) as *mut u64;
        if !p.is_null() {
            unsafe { std::ptr::write_volatile(p, 1) };
        }
    }
}

thread_local! {
    static CURRENT: Cell<*mut Thread> = const { Cell::new(std::ptr::null_mut()) };
}

pub fn set_current(t: *mut Thread) {
    CURRENT.with(|c| c.set(t));
}

/// The calling host thread's guest thread (null in none). Async-signal-safe.
pub fn current() -> *mut Thread {
    CURRENT.with(|c| c.get())
}

fn current_tid() -> u64 {
    let t = current();
    if t.is_null() {
        0
    } else {
        unsafe { (*t).tid }
    }
}
