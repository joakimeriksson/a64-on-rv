//! The persistent translation cache: translated blocks of file-backed modules (the program,
//! ld.so, the libraries) saved to disk and mapped into later runs.
//!
//! **Where.** `$A64RV_CACHE` (default `~/.cache/a64rv`; `off` disables it), then a directory
//! per translator version (a hash of the translator's sources, `build.rs`), then one per
//! module file, named after the file and a key of its identity: size, modification and
//! status-change times, inode, device and a hash of its first 4 KiB. A file that changes in
//! any way gets a new key. The directories are created private (0700); a directory or cache
//! file not owned by the user, or writable by group or others, is not used.
//!
//! **What.** A cache file holds blocks of one module file, keyed by their file offsets:
//! their RISC-V code exactly as the translator produced it for that offset (translation is a
//! pure function of the module bytes and the module-relative address, see
//! `translate`), their instruction maps and their exit stubs. Only blocks whose translation
//! read nothing but the module's own executable pages are saved (no fetch outside them,
//! guest-writable code never), and a block is used only where the running module maps the
//! pages it was translated from.
//!
//! **Format.** A header (magic, translator version, file key, flags, checksum of header and
//! directory), a directory of segments, then the segments. A segment holds up to 256 KiB of
//! code for blocks with consecutive file offsets: block records, instruction maps, exit stub
//! lists and the code, with the segment's checksum in the directory. Direct branches between
//! blocks of the same segment are saved linked (PC-relative jumps), so cached code runs
//! chained from the start.
//!
//! **Use.** The whole file is mapped (private, read/write/execute) into the code cache's
//! address range. A segment's checksum is verified the first time one of its blocks is
//! looked up; the dispatcher only enters verified blocks, and pre-linked jumps never leave
//! their segment, so code from a damaged segment never runs. Blocks are registered with the
//! code cache when the dispatcher looks them up; their code is not copied.
//!
//! **Filling.** At exit (and at execve) the blocks translated in this run that may be cached
//! are written as a new file in the module's directory (temporary name, fsync, rename: a
//! reader never sees a partial file; several processes may write at once). `a64rv
//! --pretranslate` translates a file's code ahead of time from its entry point, symbols,
//! unwind table (.eh_frame_hdr) and the branches found from there. With more than 8 files a
//! module's files are merged. When the cache is larger than its limit
//! (`A64RV_CACHE_MAX` MiB, default 512) the least recently used files go.

use super::cache::{self, Hit, Region};
use super::sys::*;
use crate::translate::{Site, Translator};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

pub const TRANSLATOR: &str = env!("A64RV_TRANSLATOR_HASH");
const MAGIC: [u8; 8] = *b"A64RVC1\0";
const HEADER: usize = 128;
const SEG_DIR: usize = 48;
const BLOCK_REC: usize = 32;
/// Code per segment: within the reach of a jal (pre-linked jumps stay in a segment).
const SEG_CODE: usize = 256 << 10;
pub const F_PRETRANSLATED: u64 = 1;
/// Persist at exit when at least this many new blocks may be cached.
pub const MIN_NEW: usize = 16;
const MAX_FILES: usize = 8;

/// Report unusable cache files (--stats): the log is the program's stderr.
pub static VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub struct Settings {
    pub dir: Option<String>,
    pub max_bytes: u64,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

fn uid() -> u32 {
    unsafe { syscall6(nr::GETUID, 0, 0, 0, 0, 0, 0) as u32 }
}

/// Owned by us and not writable by group or others?
fn private(m: &std::fs::Metadata) -> bool {
    m.uid() == uid() && m.mode() & 0o022 == 0
}

/// The cache directory for this translator version, created if needed; None when the cache
/// is off or the directory is not safe to use.
pub fn settings() -> &'static Settings {
    SETTINGS.get_or_init(|| {
        let max_bytes = std::env::var("A64RV_CACHE_MAX").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(512) << 20;
        let root = match std::env::var("A64RV_CACHE") {
            Ok(v) if v == "off" || v == "0" => return Settings { dir: None, max_bytes },
            Ok(v) if !v.is_empty() => v,
            _ => match std::env::var("HOME") {
                Ok(h) if !h.is_empty() => format!("{h}/.cache/a64rv"),
                _ => return Settings { dir: None, max_bytes },
            },
        };
        let dir = format!("{root}/{TRANSLATOR}");
        let ok = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).is_ok()
            && [root.as_str(), dir.as_str()].iter().all(|d| std::fs::metadata(d).map(|m| m.is_dir() && private(&m)).unwrap_or(false));
        Settings { dir: if ok { Some(dir) } else { None }, max_bytes }
    })
}

pub fn root() -> Option<String> {
    let d = settings().dir.as_ref()?;
    Some(d.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default())
}

/// Fast checksum (two interleaved multiply-xor lanes over 64-bit words).
pub fn checksum(b: &[u8]) -> u64 {
    let (mut h1, mut h2) = (0x9e37_79b9_7f4a_7c15u64, 0xc2b2_ae3d_27d4_eb4fu64);
    let mut it = b.chunks_exact(16);
    for c in &mut it {
        let a = u64::from_le_bytes(c[0..8].try_into().unwrap());
        let d = u64::from_le_bytes(c[8..16].try_into().unwrap());
        h1 = (h1 ^ a).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(23);
        h2 = (h2 ^ d).wrapping_mul(0xff51_afd7_ed55_8ccd).rotate_left(29);
    }
    for &x in it.remainder() {
        h1 = (h1 ^ x as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h1 ^ h2.rotate_left(32) ^ b.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// A module file's identity.
#[derive(Clone)]
pub struct Ident {
    pub key: u64,
    /// The directory holding its cache files.
    pub dir: String,
}

/// The identity of the file at `path` (a /proc/self/fd/N link works too), if the cache is on.
pub fn ident(path: &str) -> Option<Ident> {
    let base = settings().dir.as_ref()?;
    let f = std::fs::File::open(path).ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    let mut head = vec![0u8; 4096];
    let n = f.read_at(&mut head, 0).ok()?;
    let v = [m.size(), m.mtime() as u64, m.mtime_nsec() as u64, m.ctime() as u64, m.ctime_nsec() as u64, m.ino(), m.dev(), checksum(&head[..n])];
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    let key = checksum(&bytes);
    let real = std::fs::read_link(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string());
    let name: String = real.rsplit('/').next().unwrap_or("x").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_' || *c == '-').take(40).collect();
    Some(Ident { key, dir: format!("{base}/{name}-{key:016x}") })
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}

/// A block as stored.
pub struct OutBlock {
    pub guest_off: u64,
    pub n_insns: u16,
    /// the bytes the translation read, around guest_off
    pub fetch_lo: u16,
    pub fetch_hi: u16,
    pub code: Vec<u32>,
    pub map: Vec<[u16; 2]>,
    pub sites: Vec<Site>,
}

/// A block to write, borrowed (from an `OutBlock`, or straight from the code cache). Its
/// exit stubs may be linked: they are written unlinked, then re-linked inside the segment.
pub struct BlockSrc<'a> {
    pub guest_off: u64,
    pub n_insns: u16,
    pub fetch_lo: u16,
    pub fetch_hi: u16,
    pub code: &'a [u32],
    pub map: &'a [[u16; 2]],
    pub sites: &'a [Site],
}

impl OutBlock {
    pub fn src(&self) -> BlockSrc<'_> {
        BlockSrc { guest_off: self.guest_off, n_insns: self.n_insns, fetch_lo: self.fetch_lo, fetch_hi: self.fetch_hi, code: &self.code, map: &self.map, sites: &self.sites }
    }
}

/// Lay the blocks out in segments and write a cache file into `dir` (tmp + rename).
pub fn write_file(dir: &str, key: u64, flags: u64, mut blocks: Vec<BlockSrc>) -> std::io::Result<String> {
    blocks.sort_by_key(|b| b.guest_off);
    blocks.dedup_by_key(|b| b.guest_off);
    // segments: consecutive blocks, up to SEG_CODE bytes of code
    let mut segs: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (k, b) in blocks.iter().enumerate() {
        let sz = (b.code.len() * 4 + 15) & !15;
        if k > start && bytes + sz > SEG_CODE {
            segs.push(start..k);
            start = k;
            bytes = 0;
        }
        bytes += sz;
    }
    if start < blocks.len() {
        segs.push(start..blocks.len());
    }
    // layout first, then everything is written in place into one buffer
    struct Lay {
        maps_at: usize,
        sites_at: usize,
        code_at: usize,
        len: usize,
    }
    let lays: Vec<Lay> = segs
        .iter()
        .map(|r| {
            let bs = &blocks[r.clone()];
            let maps_at = bs.len() * BLOCK_REC;
            let sites_at = maps_at + bs.iter().map(|b| b.map.len() * 4).sum::<usize>();
            let code_at = (sites_at + bs.iter().map(|b| b.sites.len() * 8).sum::<usize>() + 15) & !15;
            let words: usize = bs.iter().map(|b| (b.code.len() + 3) & !3).sum();
            Lay { maps_at, sites_at, code_at, len: (code_at + 4 * words + 15) & !15 }
        })
        .collect();
    let body_start = HEADER + segs.len() * SEG_DIR;
    let total: usize = lays.iter().map(|l| l.len).sum();
    let mut body = vec![0u8; total];
    let mut dir_recs: Vec<u8> = Vec::with_capacity(segs.len() * SEG_DIR);
    let mut at = 0usize;
    for (r, lay) in segs.iter().zip(&lays) {
        let bs = &blocks[r.clone()];
        let n = bs.len();
        let seg = &mut body[at..at + lay.len];
        let (mut mo, mut so, mut cw) = (lay.maps_at, lay.sites_at, 0usize);
        let mut code_offs = Vec::with_capacity(n);
        for (i, b) in bs.iter().enumerate() {
            let rec = i * BLOCK_REC;
            code_offs.push(cw);
            seg[rec..rec + 8].copy_from_slice(&b.guest_off.to_le_bytes());
            seg[rec + 8..rec + 12].copy_from_slice(&(cw as u32).to_le_bytes());
            seg[rec + 12..rec + 16].copy_from_slice(&(b.code.len() as u32).to_le_bytes());
            seg[rec + 16..rec + 20].copy_from_slice(&(mo as u32).to_le_bytes());
            seg[rec + 20] = b.map.len() as u8;
            seg[rec + 21] = b.n_insns as u8;
            seg[rec + 22] = b.sites.len() as u8;
            seg[rec + 24..rec + 28].copy_from_slice(&(so as u32).to_le_bytes());
            seg[rec + 28..rec + 30].copy_from_slice(&b.fetch_lo.to_le_bytes());
            seg[rec + 30..rec + 32].copy_from_slice(&b.fetch_hi.to_le_bytes());
            // (little-endian host: the in-memory layout is the file layout)
            let c0 = lay.code_at + 4 * cw;
            unsafe {
                let dst = seg.as_mut_ptr();
                std::ptr::copy_nonoverlapping(b.map.as_ptr() as *const u8, dst.add(mo), b.map.len() * 4);
                std::ptr::copy_nonoverlapping(b.sites.as_ptr() as *const u8, dst.add(so), b.sites.len() * 8);
                std::ptr::copy_nonoverlapping(b.code.as_ptr() as *const u8, dst.add(c0), b.code.len() * 4);
                let code = std::slice::from_raw_parts_mut(dst.add(c0) as *mut u32, b.code.len());
                for st in b.sites {
                    if st.word as usize + 8 <= code.len() {
                        cache::unlink_words(code, st.word as usize);
                    }
                }
            }
            mo += b.map.len() * 4;
            so += b.sites.len() * 8;
            cw += (b.code.len() + 3) & !3;
        }
        // pre-link the direct branches between blocks of this segment
        for (i, b) in bs.iter().enumerate() {
            for st in b.sites {
                let target = (b.guest_off as i64 + st.delta as i64) as u64;
                if let Ok(j) = bs.binary_search_by_key(&target, |x| x.guest_off) {
                    let site = code_offs[i] + st.word as usize;
                    let w = cache::jal_x0((code_offs[j] as i64 - site as i64) * 4);
                    seg[lay.code_at + 4 * site..lay.code_at + 4 * site + 4].copy_from_slice(&w.to_le_bytes());
                }
            }
        }
        dir_recs.extend_from_slice(&bs[0].guest_off.to_le_bytes());
        dir_recs.extend_from_slice(&bs[n - 1].guest_off.to_le_bytes());
        dir_recs.extend_from_slice(&((body_start + at) as u64).to_le_bytes());
        dir_recs.extend_from_slice(&(lay.len as u64).to_le_bytes());
        dir_recs.extend_from_slice(&checksum(seg).to_le_bytes());
        dir_recs.extend_from_slice(&(n as u32).to_le_bytes());
        dir_recs.extend_from_slice(&(lay.code_at as u32).to_le_bytes());
        at += lay.len;
    }
    let file_len = (body_start + body.len()) as u64;
    let mut hdr = vec![0u8; HEADER];
    hdr[0..8].copy_from_slice(&MAGIC);
    hdr[8..16].copy_from_slice(&u64::from_str_radix(TRANSLATOR, 16).unwrap_or(0).to_le_bytes());
    hdr[16..24].copy_from_slice(&key.to_le_bytes());
    hdr[24..32].copy_from_slice(&flags.to_le_bytes());
    hdr[32..40].copy_from_slice(&(segs.len() as u64).to_le_bytes());
    hdr[40..48].copy_from_slice(&file_len.to_le_bytes());
    let mut sum_in = hdr.clone();
    sum_in.extend_from_slice(&dir_recs);
    hdr[48..56].copy_from_slice(&checksum(&sum_in).to_le_bytes());

    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut rnd = [0u8; 8];
    getrandom(&mut rnd);
    let tmp = format!("{dir}/.tmp-{:016x}", u64::from_le_bytes(rnd));
    let fin = format!("{dir}/{:016x}.a64c", u64::from_le_bytes(rnd) ^ checksum(&hdr));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(&hdr)?;
        f.write_all(&dir_recs)?;
        f.write_all(&body)?;
        // (no fsync: after a crash a renamed but incomplete file fails its checksums)
        std::fs::rename(&tmp, &fin)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }

    res.map(|_| fin)
}

/// The cache files of a module's directory.
fn files_in(dir: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<String> = rd.flatten().map(|e| e.path().to_string_lossy().into_owned()).filter(|p| p.ends_with(".a64c")).collect();
    v.sort();
    v
}

/// A cache file, read and checked: header and directory (segments are checked by the user).
struct FileImage {
    flags: u64,
    dir: Vec<u8>,
    n_segs: usize,
    len: u64,
}

fn open_checked(path: &str, key: u64) -> Option<(std::fs::File, FileImage)> {
    let f = std::fs::File::open(path).ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file() || !private(&m) || m.size() < HEADER as u64 {
        return None;
    }
    let mut hdr = vec![0u8; HEADER];
    f.read_exact_at(&mut hdr, 0).ok()?;
    if hdr[0..8] != MAGIC || rd64(&hdr, 8) != u64::from_str_radix(TRANSLATOR, 16).unwrap_or(0) || rd64(&hdr, 16) != key {
        return None;
    }
    let n_segs = rd64(&hdr, 32) as usize;
    let len = rd64(&hdr, 40);
    if len != m.size() || n_segs > (len as usize) / SEG_DIR {
        return None;
    }
    let mut dir = vec![0u8; n_segs * SEG_DIR];
    f.read_exact_at(&mut dir, HEADER as u64).ok()?;
    let want = rd64(&hdr, 48);
    let mut sum_in = hdr.clone();
    sum_in[48..56].fill(0);
    sum_in.extend_from_slice(&dir);
    if checksum(&sum_in) != want {
        return None;
    }
    for k in 0..n_segs {
        let (off, l) = (rd64(&dir, k * SEG_DIR + 16), rd64(&dir, k * SEG_DIR + 24));
        if off.checked_add(l).map(|e| e > len).unwrap_or(true) {
            return None;
        }
    }
    Some((f, FileImage { flags: rd64(&hdr, 24), dir, n_segs, len }))
}

/// A cache file mapped into the code cache.
pub struct Loaded {
    pub path: String,
    base: u64,
    len: u64,
    n_segs: usize,
    dir: Vec<u8>,
    /// per segment: 0 not checked, 1 good, 2 bad
    state: Vec<AtomicU8>,
    /// Where the file is mapped in the guest (lock-free, for the signal handler): file
    /// offsets [lo, hi) are at guest address file offset + delta.
    placements: [[std::sync::atomic::AtomicU64; 3]; 8],
    n_placements: std::sync::atomic::AtomicUsize,
}

/// A cached block, found.
pub struct Found {
    pub host: u64,
    pub code_words: u32,
    pub n_insns: u32,
    pub fetch_lo: u64,
    pub fetch_hi: u64,
    pub map_ptr: u64,
    pub map_len: u32,
    pub sites_ptr: u64,
    pub sites_len: u32,
}

impl Loaded {
    fn seg(&self, k: usize) -> (u64, u64, u64, u64, u64, usize, usize) {
        let d = &self.dir[k * SEG_DIR..];
        (rd64(d, 0), rd64(d, 8), rd64(d, 16), rd64(d, 24), rd64(d, 32), rd32(d, 40) as usize, rd32(d, 44) as usize)
    }

    fn mem(&self, off: u64, len: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts((self.base + off) as *const u8, len) }
    }

    fn verified(&self, k: usize) -> bool {
        match self.state[k].load(Ordering::Acquire) {
            1 => true,
            2 => false,
            _ => {
                let (_, _, off, len, sum, _, _) = self.seg(k);
                let ok = checksum(self.mem(off, len as usize)) == sum;
                self.state[k].store(if ok { 1 } else { 2 }, Ordering::Release);
                if !ok && verbose() {
                    crate::rtlog!("[a64rv] cache: {} segment {k} is damaged; not used", self.path);
                }
                ok
            }
        }
    }

    /// The block starting at file offset `off`.
    pub fn lookup(&self, off: u64) -> Option<Found> {
        // last segment whose first block is at or before off
        let (mut lo, mut hi) = (0usize, self.n_segs);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.seg(mid).0 <= off {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let k = lo.checked_sub(1)?;
        let (glo, ghi, soff, _, _, n, code_at) = self.seg(k);
        if off < glo || off > ghi || !self.verified(k) {
            return None;
        }
        let recs = self.mem(soff, n * BLOCK_REC);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let g = rd64(recs, mid * BLOCK_REC);
            if g == off {
                let r = &recs[mid * BLOCK_REC..];
                return Some(Found {
                    host: self.base + soff + code_at as u64 + 4 * rd32(r, 8) as u64,
                    code_words: rd32(r, 12),
                    n_insns: r[21] as u32,
                    fetch_lo: rd16(r, 28) as u64,
                    fetch_hi: rd16(r, 30) as u64,
                    map_ptr: self.base + soff + rd32(r, 16) as u64,
                    map_len: r[20] as u32,
                    sites_ptr: self.base + soff + rd32(r, 24) as u64,
                    sites_len: r[22] as u32,
                });
            }
            if g < off {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    /// Unlink the pre-linked jumps (in checked segments) into blocks whose first instruction
    /// lies in file offsets [lo, hi): their code is going away. Returns how many.
    pub fn unlink_into(&self, lo: u64, hi: u64) -> usize {
        let mut n_unlinked = 0;
        for k in 0..self.n_segs {
            if self.state[k].load(Ordering::Acquire) != 1 {
                continue;
            }
            let (_, _, soff, _, _, n, code_at) = self.seg(k);
            let recs = self.mem(soff, n * BLOCK_REC).to_vec();
            for i in 0..n {
                let r = &recs[i * BLOCK_REC..];
                let g = rd64(r, 0);
                let code = self.base + soff + code_at as u64 + 4 * rd32(r, 8) as u64;
                let sites = self.mem(soff + rd32(r, 24) as u64, 8 * r[22] as usize).to_vec();
                for s in sites.chunks_exact(8) {
                    let t = (g as i64 + rd32(s, 4) as i32 as i64) as u64;
                    if t >= lo && t < hi {
                        let w = (code + 4 * rd32(s, 0) as u64) as *mut u32;
                        unsafe {
                            if w.read() != cache::STUB_J {
                                std::ptr::write_volatile(w, cache::STUB_J);
                                n_unlinked += 1;
                            }
                        }
                    }
                }
            }
        }
        n_unlinked
    }

    /// Every block of the file, unlinked (for merging files).
    fn blocks(&self, out: &mut Vec<OutBlock>) {
        for k in 0..self.n_segs {
            if !self.verified(k) {
                continue;
            }
            let (_, _, soff, _, _, n, code_at) = self.seg(k);
            for i in 0..n {
                let r = self.mem(soff + (i * BLOCK_REC) as u64, BLOCK_REC);
                let words = rd32(r, 12) as usize;
                let code_p = soff + code_at as u64 + 4 * rd32(r, 8) as u64;
                let mut code: Vec<u32> = self.mem(code_p, words * 4).chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
                let map: Vec<[u16; 2]> = self.mem(soff + rd32(r, 16) as u64, 4 * r[20] as usize).chunks_exact(4).map(|c| [rd16(c, 0), rd16(c, 2)]).collect();
                let sites: Vec<Site> = self.mem(soff + rd32(r, 24) as u64, 8 * r[22] as usize).chunks_exact(8).map(|c| Site { word: rd32(c, 0), delta: rd32(c, 4) as i32 }).collect();
                for s in &sites {
                    if (s.word as usize) + 8 <= code.len() {
                        cache::unlink_words(&mut code, s.word as usize);
                    }
                }
                out.push(OutBlock { guest_off: rd64(r, 0), n_insns: r[21] as u16, fetch_lo: rd16(r, 28), fetch_hi: rd16(r, 30), code, map, sites });
            }
        }
    }
}

impl Loaded {
    fn new(path: String, base: u64, len: u64, img: FileImage) -> Loaded {
        Loaded {
            path,
            base,
            len,
            n_segs: img.n_segs,
            state: (0..img.n_segs).map(|_| AtomicU8::new(0)).collect(),
            dir: img.dir,
            placements: Default::default(),
            n_placements: Default::default(),
        }
    }

    /// The file's offsets [lo, hi) are mapped at guest address offset + delta.
    pub fn place(&self, lo: u64, hi: u64, delta: u64) {
        let k = self.n_placements.load(Ordering::Acquire);
        if self.placements[..k].iter().any(|p| p[0].load(Ordering::Relaxed) == lo && p[1].load(Ordering::Relaxed) == hi && p[2].load(Ordering::Relaxed) == delta) {
            return;
        }
        if k < self.placements.len() {
            for (a, v) in self.placements[k].iter().zip([lo, hi, delta]) {
                a.store(v, Ordering::Relaxed);
            }
            self.n_placements.store(k + 1, Ordering::Release);
        }
    }

    /// Is part of file offsets [lo, hi) placed already, at another guest address?
    pub fn placed_elsewhere(&self, lo: u64, hi: u64, delta: u64) -> bool {
        let n = self.n_placements.load(Ordering::Acquire);
        self.placements[..n].iter().any(|p| lo < p[1].load(Ordering::Relaxed) && hi > p[0].load(Ordering::Relaxed) && p[2].load(Ordering::Relaxed) != delta)
    }

    fn delta_of(&self, off: u64) -> Option<u64> {
        let n = self.n_placements.load(Ordering::Acquire);
        self.placements[..n].iter().find(|p| off >= p[0].load(Ordering::Relaxed) && off < p[1].load(Ordering::Relaxed)).map(|p| p[2].load(Ordering::Relaxed))
    }
}

impl Region for Loaded {
    fn host_range(&self) -> (u64, u64) {
        (self.base, self.base + self.len)
    }

    fn guest_of(&self, hpc: u64) -> Option<Hit> {
        let off = hpc - self.base;
        let (mut lo, mut hi) = (0usize, self.n_segs);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.seg(mid).2 <= off {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let k = lo.checked_sub(1)?;
        let (_, _, soff, slen, _, n, code_at) = self.seg(k);
        if off >= soff + slen || off < soff + code_at as u64 || self.state[k].load(Ordering::Acquire) != 1 {
            return None;
        }
        let word = ((off - soff - code_at as u64) / 4) as u32;
        let recs = self.mem(soff, n * BLOCK_REC);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if rd32(recs, mid * BLOCK_REC + 8) <= word {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let r = &recs[lo.checked_sub(1)? * BLOCK_REC..];
        let (start, words) = (rd32(r, 8), rd32(r, 12));
        if word >= start + words {
            return None;
        }
        let map_b = self.mem(soff + rd32(r, 16) as u64, 4 * r[20] as usize);
        let map = unsafe { std::slice::from_raw_parts(map_b.as_ptr() as *const [u16; 2], map_b.len() / 4) };
        let idx = cache::map_find(map, word - start);
        let block_pc = rd64(r, 0).wrapping_add(self.delta_of(rd64(r, 0))?);
        Some(Hit { guest_pc: block_pc + 4 * idx as u64, block_pc, n_insns: r[21] as u64 })
    }
}

/// Map the cache files of a module file (directory `dir`, key `key`). `reserve` hands out
/// code-cache address space.
pub fn load(ident: &Ident, reserve: &mut dyn FnMut(u64) -> Option<u64>) -> Vec<&'static Loaded> {
    let mut out = Vec::new();
    for p in files_in(&ident.dir) {
        let Some((f, img)) = open_checked(&p, ident.key) else {
            if verbose() {
                crate::rtlog!("[a64rv] cache: {p} is not valid; not used");
            }
            // ours (in our private directory) and unusable: it goes
            if std::fs::metadata(&p).map(|m| private(&m)).unwrap_or(false) {
                let _ = std::fs::remove_file(&p);
            }
            continue;
        };
        let Some(base) = reserve(img.len) else { break };
        let r = mmap(base, img.len, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_FIXED, std::os::fd::AsRawFd::as_raw_fd(&f) as i64, 0);
        if is_err(r) {
            // (a file system mounted noexec: read it into the anonymous code cache instead)
            let buf = unsafe { std::slice::from_raw_parts_mut(base as *mut u8, img.len as usize) };
            if f.read_exact_at(buf, 0).is_err() {
                continue;
            }
        }
        let _ = f.set_modified(std::time::SystemTime::now()); // least recently used goes first
        if std::env::var_os("A64RV_CACHE_DEBUG").is_some() {
            crate::rtlog!("[a64rv] cache: mapped {p} at {base:#x}..{:#x}", base + img.len);
        }
        let len = img.len;
        let l: &'static Loaded = Box::leak(Box::new(Loaded::new(p, base, len, img)));
        cache::add_region(l);
        out.push(l);
    }
    out
}

/// Save new blocks of a module file. When the directory has many files, the new blocks
/// and all files but the largest are merged into one (the large one, typically from the
/// first run, is left alone: merging it would rewrite most of the cache).
pub fn save(ident: &Ident, blocks: Vec<BlockSrc>, flags: u64) {
    if blocks.is_empty() {
        return;
    }
    let mut old: Vec<OutBlock> = Vec::new();
    let mut existing: Vec<(u64, String)> = files_in(&ident.dir).into_iter().map(|p| (std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0), p)).collect();
    let mut blocks = blocks;
    let mut merged = Vec::new();
    if existing.len() >= MAX_FILES {
        existing.sort();
        existing.pop(); // the largest stays
        for (_, p) in &existing {
            let Some((f, img)) = open_checked(p, ident.key) else { continue };
            let mut buf = vec![0u8; img.len as usize];
            if f.read_exact_at(&mut buf, 0).is_ok() {
                let len = img.len;
                let l = Loaded::new(p.clone(), buf.as_ptr() as u64, len, img);
                l.blocks(&mut old);
                merged.push(p.clone());
            }
        }
    }
    // (this run's blocks first: they win when a block is in both)
    blocks.extend(old.iter().map(|b| b.src()));
    match write_file(&ident.dir, ident.key, flags, blocks) {
        Ok(_) => {
            for p in merged {
                let _ = std::fs::remove_file(p);
            }
        }
        // a read-only or foreign file system (e.g. inside a sandbox) is not worth a message
        Err(e) if matches!(e.raw_os_error(), Some(30) | Some(13) | Some(1)) => {}
        Err(e) => crate::rtlog!("[a64rv] cache: cannot write to {}: {e}", ident.dir),
    }
}

/// Remove the least recently used cache files while the cache is over its limit (and
/// temporary files left by processes that died while writing).
pub fn evict() {
    let Some(root) = root() else { return };
    let max = settings().max_bytes;
    let mut files: Vec<(std::time::SystemTime, u64, String)> = Vec::new();
    let now = std::time::SystemTime::now();
    let walk = |d: &str| std::fs::read_dir(d).map(|r| r.flatten().map(|e| e.path().to_string_lossy().into_owned()).collect::<Vec<_>>()).unwrap_or_default();
    for v in walk(&root) {
        for m in walk(&v) {
            for f in walk(&m) {
                let Ok(md) = std::fs::symlink_metadata(&f) else { continue };
                let t = md.modified().unwrap_or(now);
                if f.rsplit('/').next().unwrap_or("").starts_with(".tmp-") {
                    if now.duration_since(t).map(|d| d.as_secs() > 600).unwrap_or(false) {
                        let _ = std::fs::remove_file(&f);
                    }
                    continue;
                }
                files.push((t, md.len(), f));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= max {
        return;
    }
    files.sort();
    for (_, len, f) in files {
        if total <= max / 10 * 9 {
            break;
        }
        if std::fs::remove_file(&f).is_ok() {
            total -= len;
        }
    }
}

// ---- ahead-of-time translation ----

const PT_GNU_EH_FRAME: u32 = 0x6474_e550;

/// Code entry points of an ELF file, as file offsets: the entry point, function symbols
/// (dynamic and static symbol tables) and the start of every function in the unwind table.
fn entry_points(data: &[u8], elf: &crate::elf::Elf, to_off: &dyn Fn(u64) -> Option<u64>) -> Vec<u64> {
    let mut v = Vec::new();
    if let Some(o) = to_off(elf.entry) {
        v.push(o);
    }
    // section headers: SHT_SYMTAB (2) and SHT_DYNSYM (11)
    let shoff = rd64(data, 0x28) as usize;
    let (shentsize, shnum) = (rd16(data, 0x3a) as usize, rd16(data, 0x3c) as usize);
    for k in 0..shnum {
        let sh = shoff + k * shentsize;
        if sh + 64 > data.len() {
            break;
        }
        let ty = rd32(data, sh + 4);
        if ty != 2 && ty != 11 {
            continue;
        }
        let (off, size, ent) = (rd64(data, sh + 24) as usize, rd64(data, sh + 32) as usize, rd64(data, sh + 56).max(24) as usize);
        let mut o = off;
        while o + 24 <= (off + size).min(data.len()) {
            let info = data[o + 4];
            let shndx = rd16(data, o + 6);
            let value = rd64(data, o + 8);
            if info & 0xf == 2 && shndx != 0 {
                if let Some(x) = to_off(value) {
                    v.push(x);
                }
            }
            o += ent;
        }
    }
    // .eh_frame_hdr: the binary search table of function starts (datarel sdata4 encoding)
    for p in &elf.phdrs {
        if p.p_type != PT_GNU_EH_FRAME {
            continue;
        }
        let h = p.offset as usize;
        if h + 12 > data.len() || data[h] != 1 || data[h + 3] != 0x3b {
            continue;
        }
        let mut o = h + 4;
        // eh_frame_ptr (encoding data[h+1]) and fde_count (data[h+2]): 4 bytes each for the
        // usual sdata4/udata4 encodings
        if data[h + 1] & 0x0f != 0x0b || data[h + 2] & 0x0f != 0x03 {
            continue;
        }
        o += 4;
        let count = rd32(data, o) as usize;
        o += 4;
        for _ in 0..count {
            if o + 8 > data.len() {
                break;
            }
            let loc = (p.vaddr as i64 + rd32(data, o) as i32 as i64) as u64;
            if let Some(x) = to_off(loc) {
                v.push(x);
            }
            o += 8;
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Translate the code of an AArch64 ELF file ahead of time into the cache. Returns the
/// number of blocks saved.
pub fn pretranslate_file(path: &str, force: bool) -> Result<usize, String> {
    let ident = ident(path).ok_or("the cache is off or the file cannot be read")?;
    if !force {
        for p in files_in(&ident.dir) {
            if let Some((_, img)) = open_checked(&p, ident.key) {
                if img.flags & F_PRETRANSLATED != 0 {
                    return Ok(0);
                }
            }
        }
    }
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let elf = crate::elf::Elf::parse(&data, &mut |off, len| data.get(off as usize..off as usize + len).map(|b| b.to_vec()))?;
    if data.len() < 64 || rd16(&data, 18) != crate::elf::EM_AARCH64 {
        return Err("not an AArch64 ELF file".into());
    }
    // executable file ranges, as ld.so maps them: whole pages
    let mut ranges: Vec<(u64, u64, u64)> = Vec::new(); // (file lo, file hi, vaddr of lo)
    for p in elf.loads().filter(|p| p.flags & crate::elf::PF_X != 0) {
        let lo = p.offset & !0xfff;
        let hi = (((p.vaddr & 0xfff) + p.filesz + 0xfff) & !0xfff) + lo;
        ranges.push((lo, hi.min(data.len() as u64 & !3), p.vaddr & !0xfff));
    }
    let in_code = |o: u64| ranges.iter().any(|r| o >= r.0 && o + 4 <= r.1);
    let to_off = |va: u64| ranges.iter().find(|r| va >= r.2 && va - r.2 + r.0 + 4 <= r.1).map(|r| va - r.2 + r.0).filter(|o| o & 3 == 0);
    let mut work = entry_points(&data, &elf, &to_off);
    let mut seen: std::collections::HashSet<u64> = work.iter().copied().collect();
    let mut tr = Translator::new();
    let mut out = Vec::new();
    let max_code = settings().max_bytes / 2;
    let mut code_bytes = 0u64;
    while let Some(pc) = work.pop() {
        let boundary = std::cell::Cell::new(false);
        let fetch = |a: u64| -> Option<u32> {
            if in_code(a) {
                Some(rd32(&data, a as usize))
            } else {
                boundary.set(true);
                None
            }
        };
        if !tr.translate(pc, &fetch) {
            continue;
        }
        let n = tr.n_insns as u64;
        let mut next: Vec<u64> = tr.sites.iter().map(|s| (pc as i64 + s.delta as i64) as u64).collect();
        if matches!(tr.last_inst(), Some(crate::a64::decode::Inst::B { link: true, .. }) | Some(crate::a64::decode::Inst::BrReg { kind: crate::a64::decode::BrKind::Blr, .. }) | Some(crate::a64::decode::Inst::Svc { .. })) {
            next.push(pc + 4 * n); // the return site
        }
        for t in next {
            if in_code(t) && t & 3 == 0 && seen.insert(t) {
                work.push(t);
            }
        }
        if boundary.get() {
            continue;
        }
        code_bytes += 4 * tr.code().len() as u64;
        out.push(OutBlock {
            guest_off: pc,
            n_insns: n as u16,
            fetch_lo: tr.fetch_lo as u16,
            fetch_hi: tr.fetch_hi as u16,
            code: tr.code().to_vec(),
            map: tr.map.iter().map(|&(w, i)| [w as u16, i as u16]).collect(),
            sites: tr.sites.clone(),
        });
        if code_bytes > max_code {
            break;
        }
    }
    let n = out.len();
    if n > 0 {
        write_file(&ident.dir, ident.key, F_PRETRANSLATED, out.iter().map(|b| b.src()).collect()).map_err(|e| e.to_string())?;
        evict();
    }
    Ok(n)
}

/// `a64rv --pretranslate [--force] <file|dir>...`: translate the AArch64 ELF files given
/// (directories: recursively) into the cache.
pub fn pretranslate_main(args: &[String]) -> i32 {
    let force = args.iter().any(|a| a == "--force");
    let mut files = Vec::new();
    fn walk(p: &std::path::Path, out: &mut Vec<String>) {
        if let Ok(m) = std::fs::symlink_metadata(p) {
            if m.is_dir() {
                if let Ok(rd) = std::fs::read_dir(p) {
                    let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
                    v.sort();
                    for q in v {
                        walk(&q, out);
                    }
                }
            } else if m.is_file() && super::syscall::is_a64_elf(&p.to_string_lossy()) {
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    for a in args.iter().filter(|a| !a.starts_with("--")) {
        walk(std::path::Path::new(a), &mut files);
    }
    if settings().dir.is_none() {
        crate::rtlog!("a64rv: the translation cache is off (A64RV_CACHE) or its directory is not usable");
        return 1;
    }
    let mut status = 0;
    for f in files {
        let t = std::time::Instant::now();
        match pretranslate_file(&f, force) {
            Ok(0) => crate::rtlog!("{f}: already in the cache"),
            Ok(n) => crate::rtlog!("{f}: {n} blocks in {:.1} s", t.elapsed().as_secs_f64()),
            Err(e) => {
                crate::rtlog!("{f}: {e}");
                status = 1;
            }
        }
    }
    status
}

/// A block of this run, for saving: its code in the code cache (exit stubs maybe linked).
///
/// # Safety
/// `e` must describe a block of the code cache (whose memory is never freed).
pub unsafe fn block_src(e: &cache::IndexEntry) -> BlockSrc<'static> {
    let words = ((e.host_end - e.host_start) / 4) as usize;
    BlockSrc {
        guest_off: e.module_off,
        n_insns: e.n_insns as u16,
        fetch_lo: (e.fetch >> 16) as u16,
        fetch_hi: e.fetch as u16,
        code: std::slice::from_raw_parts(e.host_start as *const u32, words),
        map: std::slice::from_raw_parts(e.map_ptr as *const [u16; 2], e.map_len as usize),
        sites: if e.sites_len == 0 { &[] } else { std::slice::from_raw_parts(e.sites_ptr as *const Site, e.sites_len as usize) },
    }
}
