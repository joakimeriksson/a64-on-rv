//! Translator speed: translate blocks from an AArch64 ELF's code and report the rate.
//!   cargo run --release --example tbench -- <aarch64-elf> [blocks] [passes]
//! (more passes over the same blocks make a run long enough to profile)
use a64rv::elf::{Elf, PF_X};
use a64rv::translate::Translator;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = std::fs::read(&args[1]).expect("read");
    let n: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(200_000);
    let passes: usize = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(1);
    let elf = Elf::parse(&data, &mut |off, len| data.get(off as usize..off as usize + len).map(|b| b.to_vec())).expect("elf");
    let seg = elf.loads().filter(|p| p.flags & PF_X != 0).max_by_key(|p| p.filesz).unwrap();
    let code = &data[seg.offset as usize..(seg.offset + seg.filesz) as usize];
    let base = code.as_ptr() as u64;
    let end = base + code.len() as u64;
    let fetch = |a: u64| if a >= base && a + 4 <= end { Some(unsafe { (a as *const u32).read_unaligned() }) } else { None };
    let mut tr = Translator::new();
    let t = Instant::now();
    let (mut insns, mut words, mut blocks) = (0u64, 0u64, 0u64);
    for _ in 0..passes {
        let mut pc = base;
        let first = blocks;
        while blocks - first < n as u64 && pc + 4 <= end {
            if tr.translate(pc, &fetch) {
                insns += tr.n_insns as u64;
                words += tr.code().len() as u64;
                pc += 4 * tr.n_insns as u64;
            } else {
                pc += 4;
            }
            blocks += 1;
        }
    }
    let dt = t.elapsed();
    println!("{blocks} blocks, {insns} guest insns -> {words} host insns in {:?}: {:.2} us/block, {:.0} ns/insn, {:.1} host words per guest insn",
        dt, dt.as_secs_f64() * 1e6 / blocks as f64, dt.as_secs_f64() * 1e9 / insns as f64, words as f64 / insns as f64);
}
