//! The translation cache.
//!
//! Translated blocks are appended to one large RWX mapping and never moved or reused, so a
//! thread may finish running a block after it was invalidated. A hash map gives guest PC ->
//! block, a page index gives guest page -> blocks (for invalidation), and the link lists
//! remembers which exit stubs jump straight into a block, so they can be unlinked when the
//! block goes. The block index (host address -> guest address) is append-only and lock-free,
//! because the signal handler reads it.
//!
//! Everything except the block index is used under the runtime lock.

use super::sys::*;

use std::collections::HashMap as StdHashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A multiply-shift hasher for integer keys (std's SipHash is slow on the target).
#[derive(Default)]
pub struct FastHasher(u64);
impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        // the product's high bits are the well-mixed ones; fold them into the low bits the
        // table uses for bucket selection (keys like page addresses have zero low bits)
        self.0 ^ (self.0 >> 32)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7cc1_b727_220a_95);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7cc1_b727_220a_95);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64)
    }
}
pub type HashMap<K, V> = StdHashMap<K, V, BuildHasherDefault<FastHasher>>;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub type BlockFn = unsafe extern "C" fn(*mut crate::state::CpuState, u64) -> u64;

const CODE_SIZE: u64 = 1 << 30;
const INDEX_CAP: usize = 4 << 20;
const PAGE: u64 = 4096;

/// The exit stub's link word S (see translate::exit_to): `j U` (U = S + 4) when unlinked.
pub const STUB_J: u32 = 0x0040_006f; // jal x0, +4
/// The far-link words F start 24 bytes after S.
const FAR: u64 = 24;

/// Put the exit stub whose link word is `code[s]` back in its unlinked form (S and the two
/// far-link words, which jump to U = S + 1 when unlinked).
pub fn unlink_words(code: &mut [u32], s: usize) {
    code[s] = STUB_J;
    code[s + 6] = jal_x0(-20);
    code[s + 7] = jal_x0(-24);
}

pub fn jal_x0(off: i64) -> u32 {
    let i = off as u32;
    (((i >> 20) & 1) << 31) | (((i >> 1) & 0x3ff) << 21) | (((i >> 11) & 1) << 20) | (((i >> 12) & 0xff) << 12) | 0x6f
}

/// Addresses of the entry trampoline's entry points (`translate::Trampoline`), written once
/// at start-up at the beginning of the code cache.
pub static ENTER: AtomicU64 = AtomicU64::new(0);
pub static ABANDON_SAVE: AtomicU64 = AtomicU64::new(0);
pub static ABANDON_NOSAVE: AtomicU64 = AtomicU64::new(0);

/// Incremented whenever translations are dropped: per-thread lookup tables compare it.
pub static EPOCH: AtomicU64 = AtomicU64::new(0);

/// Incremented whenever code is written (blocks, links, unlinks). Code is flushed from the
/// writing hart's instruction cache only (marking the others stale, which the kernel
/// handles when a thread migrates); a thread compares this before running blocks it got
/// from the dispatcher and executes `fence.i` when code changed since it last did.
pub static CODE_GEN: AtomicU64 = AtomicU64::new(0);

/// Flush this hart's instruction cache and mark the other harts stale (the kernel flushes
/// them when it next runs this process there). Returns the new CODE_GEN.
pub fn flush_local(start: u64, end: u64) -> u64 {
    unsafe {
        syscall6(nr::RISCV_FLUSH_ICACHE, start, end, 1 /* SYS_RISCV_FLUSH_ICACHE_LOCAL */, 0, 0, 0);
    }
    CODE_GEN.fetch_add(1, Ordering::Release) + 1
}

#[repr(C)]
pub struct IndexEntry {
    pub host_start: u64,
    pub host_end: u64,
    pub guest_pc: u64,
    pub n_insns: u64,
    /// The instruction map: `map_len` (host word, guest instruction) pairs of u16.
    pub map_ptr: u64,
    pub map_len: u64,
    /// module file (`rt::Inner::files`) + 1, or 0
    pub module: u64,
    /// file offset of the first instruction
    pub module_off: u64,
    /// exit stubs: `sites_len` (link word index, target offset from the block) pairs
    pub sites_ptr: u64,
    pub sites_len: u32,
    pub flags: u32,
    /// the guest bytes the translation read: (bytes before guest_pc) << 16 | bytes from it
    pub fetch: u32,
    pub _pad: u32,
}

/// `IndexEntry::flags`: the block may be saved in the persistent cache; it came from the
/// persistent cache; it was invalidated.
pub const B_CACHEABLE: u32 = 1;
pub const B_CACHED: u32 = 2;
pub const B_DEAD: u32 = 4;

/// What a host code address belongs to.
#[derive(Clone, Copy)]
pub struct Hit {
    /// the guest instruction
    pub guest_pc: u64,
    /// the block's first guest instruction and its length
    pub block_pc: u64,
    pub n_insns: u64,
}

/// Instruction-map lookup: the guest instruction whose code contains host word `word`.
pub fn map_find(map: &[[u16; 2]], word: u32) -> u32 {
    map.iter().rev().find(|e| e[0] as u32 <= word).map(|e| e[1] as u32).unwrap_or(0)
}

/// Persistent-cache code mapped into the code cache (see `tcache`), for host -> guest
/// lookups from the signal handler: lock-free, append-only.
pub trait Region: Sync {
    fn host_range(&self) -> (u64, u64);
    fn guest_of(&self, hpc: u64) -> Option<Hit>;
}
static REGIONS: [AtomicU64; 512] = [const { AtomicU64::new(0) }; 512];
static N_REGIONS: AtomicUsize = AtomicUsize::new(0);
/// The regions themselves (fat pointers), leaked: `REGIONS` holds addresses of these boxes.
pub fn add_region(r: &'static dyn Region) {
    let k = N_REGIONS.load(Ordering::Acquire);
    if k >= REGIONS.len() {
        return;
    }
    let b: &'static &'static dyn Region = Box::leak(Box::new(r));
    REGIONS[k].store(b as *const &'static dyn Region as u64, Ordering::Release);
    N_REGIONS.store(k + 1, Ordering::Release);
}
fn region_of(hpc: u64) -> Option<&'static dyn Region> {
    let n = N_REGIONS.load(Ordering::Acquire);
    for r in &REGIONS[..n] {
        let p = r.load(Ordering::Acquire) as *const &'static dyn Region;
        if p.is_null() {
            continue;
        }
        let reg = unsafe { *p };
        let (a, b) = reg.host_range();
        if hpc >= a && hpc < b {
            return Some(reg);
        }
    }
    None
}

/// Append-only, lock-free for readers.
pub struct BlockIndex {
    entries: *mut IndexEntry,
    len: AtomicUsize,
    /// The blocks in the code cache proper (not mapped from the persistent cache), in
    /// address order: block numbers.
    jit: *mut u32,
    jit_len: AtomicUsize,
}
unsafe impl Sync for BlockIndex {}
unsafe impl Send for BlockIndex {}

impl BlockIndex {
    fn new() -> Result<BlockIndex, String> {
        let bytes = (INDEX_CAP * std::mem::size_of::<IndexEntry>()) as u64;
        let r = mmap(0, bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if is_err(r) {
            return Err(format!("cannot allocate the block index ({r})"));
        }
        let j = mmap(0, (INDEX_CAP * 4) as u64, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if is_err(j) {
            return Err(format!("cannot allocate the block index ({j})"));
        }
        Ok(BlockIndex { entries: r as *mut IndexEntry, len: AtomicUsize::new(0), jit: j as *mut u32, jit_len: AtomicUsize::new(0) })
    }

    fn push(&self, e: IndexEntry, jit: bool) -> usize {
        let k = self.len.load(Ordering::Relaxed);
        if k >= INDEX_CAP {
            eprint_raw("a64rv: the block index is full; stopping\n");
            exit_group(127);
        }
        unsafe { self.entries.add(k).write(e) };
        self.len.store(k + 1, Ordering::Release);
        if jit {
            let j = self.jit_len.load(Ordering::Relaxed);
            unsafe { self.jit.add(j).write(k as u32) };
            self.jit_len.store(j + 1, Ordering::Release);
        }
        k
    }

    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// # Safety
    /// Under the runtime lock (the flags are not atomic).
    pub unsafe fn set_flag(&self, k: usize, f: u32) {
        (*self.entries.add(k)).flags |= f;
    }

    pub fn get(&self, k: usize) -> &IndexEntry {
        unsafe { &*self.entries.add(k) }
    }

    /// The guest instruction whose translation contains host address `hpc`. Safe to call
    /// from a signal handler.
    pub fn guest_pc_of(&self, hpc: u64) -> Option<Hit> {
        if let Some(r) = region_of(hpc) {
            return r.guest_of(hpc);
        }
        let n = self.jit_len.load(Ordering::Acquire);
        let at = |i: usize| self.get(unsafe { *self.jit.add(i) } as usize);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if at(mid).host_start <= hpc {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let e = at(lo.checked_sub(1)?);
        if hpc >= e.host_end {
            return None;
        }
        let word = ((hpc - e.host_start) / 4) as u32;
        let map = unsafe { std::slice::from_raw_parts(e.map_ptr as *const [u16; 2], e.map_len as usize) };
        let idx = map_find(map, word);
        Some(Hit { guest_pc: e.guest_pc + 4 * idx as u64, block_pc: e.guest_pc, n_insns: e.n_insns })
    }
}

pub struct CodeCache {
    base: u64,
    used: u64,
    /// guest pc -> block (index entry number)
    map: HashMap<u64, usize>,
    /// guest page -> blocks with code in it
    pages: HashMap<u64, Vec<usize>>,
    /// block -> exit stub sites linked to it
    /// (block number -> first link node + 1), and the nodes: (site, next node + 1). No
    /// allocation per block.
    link_head: Vec<u32>,
    link_nodes: Vec<(u64, u32)>,
    pub index: &'static BlockIndex,
    pub n_invalidated: u64,
    /// Bump arena for the blocks' instruction maps (never freed).
    map_arena: (u64, u64),
}

impl CodeCache {
    pub fn new() -> Result<CodeCache, String> {
        let r = mmap(0, CODE_SIZE, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if is_err(r) {
            return Err(format!("cannot allocate the code cache ({r})"));
        }
        let index = Box::leak(Box::new(BlockIndex::new()?));
        let base = r as u64;
        let mut a = crate::rv::asm::Asm::new();
        let t = crate::translate::emit_trampoline(&mut a);
        unsafe { std::ptr::copy_nonoverlapping(a.code.as_ptr(), base as *mut u32, a.code.len()) };
        let used = ((a.code.len() as u64 * 4) + 63) & !63;
        flush_local(base, base + used);
        ENTER.store(base + 4 * t.enter as u64, Ordering::Release);
        ABANDON_SAVE.store(base + 4 * t.abandon_save as u64, Ordering::Release);
        ABANDON_NOSAVE.store(base + 4 * t.abandon_nosave as u64, Ordering::Release);
        Ok(CodeCache {
            base,
            used,
            map: HashMap::with_capacity_and_hasher(1 << 20, Default::default()),
            pages: HashMap::default(),
            link_head: Vec::with_capacity(1 << 20),
            link_nodes: Vec::with_capacity(1 << 20),
            index,
            n_invalidated: 0,
            map_arena: (0, 0),
        })
    }

    pub fn range(&self) -> (u64, u64) {
        (self.base, self.base + CODE_SIZE)
    }

    pub fn code_bytes(&self) -> u64 {
        self.used
    }

    /// Host code of the block at guest `pc`: (address, block number).
    pub fn lookup(&self, pc: u64) -> Option<(u64, usize)> {
        let &k = self.map.get(&pc)?;
        Some((self.index.get(k).host_start, k))
    }

    /// Copy `n` bytes into the arena (instruction maps, exit-stub lists; never freed).
    fn arena(&mut self, src: *const u8, n: usize) -> u64 {
        let bytes = ((n + 7) & !7) as u64;
        if self.map_arena.0 + bytes > self.map_arena.1 {
            let chunk = (1u64 << 20).max(bytes);
            let r = mmap(0, chunk, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if is_err(r) {
                eprint_raw("a64rv: out of memory\n");
                exit_group(127);
            }
            self.map_arena = (r as u64, r as u64 + chunk);
        }
        let p = self.map_arena.0;
        unsafe { std::ptr::copy_nonoverlapping(src, p as *mut u8, n) };
        self.map_arena.0 += bytes;
        p
    }

    /// Add a translated block: its code is copied into the cache.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(&mut self, pc: u64, code: &[u32], n_insns: u32, map: &[(u32, u32)], sites: &[crate::translate::Site], module: Option<(u32, u64)>, flags: u32, fetch: u32) -> (u64, usize) {
        let bytes = code.len() as u64 * 4;
        if self.used + bytes > CODE_SIZE {
            eprint_raw("a64rv: the translation cache (1 GiB) is full; stopping\n");
            exit_group(127);
        }
        let dst = self.base + self.used;
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr() as *const u8, dst as *mut u8, bytes as usize) };
        // (not flushed here: the caller flushes once before any of it runs, see find_block)
        self.used += (bytes + 15) & !15;
        let m16: Vec<[u16; 2]> = map.iter().map(|&(w, i)| [w as u16, i as u16]).collect();
        let map_ptr = self.arena(m16.as_ptr() as *const u8, m16.len() * 4);
        let sites_ptr = if sites.is_empty() { 0 } else { self.arena(sites.as_ptr() as *const u8, sites.len() * 8) };
        let e = IndexEntry {
            host_start: dst,
            host_end: dst + bytes,
            guest_pc: pc,
            n_insns: n_insns as u64,
            map_ptr,
            map_len: map.len() as u64,
            module: module.map(|m| m.0 as u64 + 1).unwrap_or(0),
            module_off: module.map(|m| m.1).unwrap_or(0),
            sites_ptr,
            sites_len: sites.len() as u32,
            flags,
            fetch,
            _pad: 0,
        };
        (dst, self.add(pc, e, true))
    }

    /// Add a block whose code is already in place (mapped from the persistent cache).
    pub fn insert_mapped(&mut self, pc: u64, e: IndexEntry) -> (u64, usize) {
        let host = e.host_start;
        (host, self.add(pc, e, false))
    }

    fn add(&mut self, pc: u64, e: IndexEntry, jit: bool) -> usize {
        let n_insns = e.n_insns;
        let k = self.index.push(e, jit);
        self.map.insert(pc, k);
        let end = pc + 4 * n_insns;
        let mut p = pc & !(PAGE - 1);
        while p < end {
            self.pages.entry(p).or_default().push(k);
            p += PAGE;
        }
        k
    }

    /// Reserve `len` bytes (page aligned) of the code cache's address space, for mapping a
    /// persistent cache file.
    pub fn reserve(&mut self, len: u64) -> Option<u64> {
        let start = (self.base + self.used + PAGE - 1) & !(PAGE - 1);
        let len = (len + PAGE - 1) & !(PAGE - 1);
        if start + len > self.base + CODE_SIZE - (64 << 20) {
            return None; // keep room for translating
        }
        self.used = start + len - self.base;
        Some(start)
    }

    /// Chain: make the exit stub whose link word is at `site` jump straight to block
    /// `target`. A site is linked at most once (an unlinked one stays unchained), so a hart
    /// in the middle of the stub never sees a half-rewritten far jump.
    ///
    /// Returns true when the site was linked already: the calling hart left through a stale
    /// copy of the stub in its instruction cache and should execute fence.i. (Links are not
    /// flushed eagerly: most exits are taken once or a few times during start-up, and a stale
    /// unlinked stub only costs a trip through the dispatcher.)
    pub fn link(&mut self, site: u64, target: usize) -> bool {
        if site < self.base || site + FAR + 8 > self.base + self.used {
            return false;
        }
        let w = site as *mut u32;
        unsafe {
            if w.read() != STUB_J {
                return true;
            }
            let t = self.index.get(target).host_start;
            let off = t.wrapping_sub(site) as i64;
            if (-(1 << 20)..(1 << 20)).contains(&off) {
                std::ptr::write_volatile(w, jal_x0(off));
            } else {
                let f = (site + FAR) as *mut u32;
                let off = t.wrapping_sub(site + FAR) as i64;
                let hi = ((off + 0x800) >> 12) as u32 & 0xfffff;
                let lo = (off - (((off + 0x800) >> 12) << 12)) as u32 & 0xfff;
                f.write((hi << 12) | (6 << 7) | 0x17); // auipc t1, hi
                f.add(1).write((lo << 20) | (6 << 15) | 0x67); // jalr zero, lo(t1)
                std::ptr::write_volatile(w, jal_x0(FAR as i64));
            }
            // No flush: a hart that still fetches the old words takes the unchained path,
            // which is just as correct.
        }
        if self.link_head.len() <= target {
            self.link_head.resize(target + 1, 0);
        }
        self.link_nodes.push((site, self.link_head[target]));
        self.link_head[target] = self.link_nodes.len() as u32;
        false
    }

    /// Drop the translations of all blocks with code in guest range [start, end). Their code
    /// stays in place (a thread may still be running it); stubs linked to them are unlinked.
    /// Returns the number of blocks dropped.
    pub fn invalidate(&mut self, start: u64, end: u64) -> usize {
        let mut victims: Vec<usize> = Vec::new();
        let mut p = start & !(PAGE - 1);
        while p < end {
            if let Some(v) = self.pages.get(&p) {
                for &k in v {
                    let e = self.index.get(k);
                    if e.guest_pc < end && e.guest_pc + 4 * e.n_insns > start && !victims.contains(&k) {
                        victims.push(k);
                    }
                }
            }
            p += PAGE;
            if self.pages.is_empty() {
                break;
            }
        }
        for &k in &victims {
            unsafe { self.index.set_flag(k, B_DEAD) };
            let e = self.index.get(k);
            if self.map.get(&e.guest_pc) == Some(&k) {
                self.map.remove(&e.guest_pc);
            }
            let mut p = e.guest_pc & !(PAGE - 1);
            while p < e.guest_pc + 4 * e.n_insns {
                if let Some(v) = self.pages.get_mut(&p) {
                    v.retain(|&b| b != k);
                    if v.is_empty() {
                        self.pages.remove(&p);
                    }
                }
                p += PAGE;
            }
            let mut n = self.link_head.get(k).copied().unwrap_or(0);
            if n != 0 {
                self.link_head[k] = 0;
            }
            while n != 0 {
                let (site, next) = self.link_nodes[n as usize - 1];
                unsafe { std::ptr::write_volatile(site as *mut u32, STUB_J) };
                flush_local(site, site + 4);
                n = next;
            }
        }
        if !victims.is_empty() {
            self.n_invalidated += victims.len() as u64;
            EPOCH.fetch_add(1, Ordering::Release);
        }
        victims.len()
    }
}
