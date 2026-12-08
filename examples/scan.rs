//! Static coverage scan: decode every word in an AArch64 ELF's executable segments and report
//! which encodings the translator would not handle, grouped by encoding class and by a
//! coarse opcode pattern. Data mixed into code (literal pools, jump tables) shows up as
//! noise; real gaps show up as frequent patterns.
//!
//!   cargo run --release --example scan -- <aarch64-elf> [top-n]
use a64rv::a64::decode::{decode, group_name, Inst};
use a64rv::elf::{Elf, PF_X};
use std::collections::HashMap;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let top: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(40);
    let data = std::fs::read(path).expect("read");
    let elf = Elf::parse(&data, &mut |off, len| data.get(off as usize..off as usize + len).map(|b| b.to_vec())).expect("elf");
    let (mut total, mut undef) = (0u64, 0u64);
    let mut groups: HashMap<&'static str, u64> = HashMap::new();
    let mut patterns: HashMap<u32, (u64, u32)> = HashMap::new();
    let mut helper = 0u64;
    for p in elf.loads().filter(|p| p.flags & PF_X != 0) {
        let seg = &data[p.offset as usize..(p.offset + p.filesz) as usize];
        for c in seg.chunks_exact(4) {
            let w = u32::from_le_bytes(c.try_into().unwrap());
            total += 1;
            match decode(w) {
                Inst::Undefined => {
                    undef += 1;
                    if group_name(w).starts_with("reserved") {
                        *groups.entry(group_name(w)).or_default() += 1;
                        continue; // mostly data (small constants) in code segments
                    }
                    *groups.entry(group_name(w)).or_default() += 1;
                    if group_name(w) == "SVE" {
                        continue;
                    }
                    // keep the opcode-ish bits, drop register fields
                    let key = w & 0xffe0_fc00;
                    let e = patterns.entry(key).or_insert((0, w));
                    e.0 += 1;
                }
                Inst::Helper { .. } => helper += 1,
                _ => {}
            }
        }
    }
    println!("{total} words in executable segments, {undef} not handled ({:.3}%), {helper} via the SIMD/FP interpreter",
        100.0 * undef as f64 / total as f64);
    let mut g: Vec<_> = groups.into_iter().collect();
    g.sort_by(|a, b| b.1.cmp(&a.1));
    for (name, n) in g {
        println!("  {n:9}  {name}");
    }
    let mut p: Vec<_> = patterns.into_iter().collect();
    p.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    println!("most frequent unhandled patterns (mask 0xffe0fc00), with one example word:");
    for (key, (n, ex)) in p.into_iter().take(top) {
        println!("  {n:8}  {key:08x}  e.g. {ex:08x}  {}", group_name(ex));
    }
}
