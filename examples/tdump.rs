//! Translate the block at a guest address of an AArch64 ELF and write the RISC-V code to a
//! file (disassemble it with `objdump -b binary -m riscv:rv64 -D <file>`).
//!   cargo run --release --example tdump -- <aarch64-elf> <hex vaddr> <out-file>
use a64rv::elf::{Elf, PF_X};
use a64rv::translate::Translator;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = std::fs::read(&args[1]).expect("read");
    let vaddr = u64::from_str_radix(args[2].trim_start_matches("0x"), 16).expect("address");
    let elf = Elf::parse(&data, &mut |off, len| data.get(off as usize..off as usize + len).map(|b| b.to_vec())).expect("elf");
    let seg = elf.loads().find(|p| p.flags & PF_X != 0 && vaddr >= p.vaddr && vaddr < p.vaddr + p.filesz).expect("address not in code");
    let fetch = |a: u64| {
        if a >= seg.vaddr && a + 4 <= seg.vaddr + seg.filesz {
            let o = (seg.offset + a - seg.vaddr) as usize;
            Some(u32::from_le_bytes(data[o..o + 4].try_into().unwrap()))
        } else {
            None
        }
    };
    let mut tr = Translator::new();
    assert!(tr.translate(vaddr, &fetch));
    let bytes: Vec<u8> = tr.code().iter().flat_map(|w| w.to_le_bytes()).collect();
    std::fs::write(&args[3], bytes).expect("write");
    println!("{} guest instructions -> {} host instructions; map {:?}", tr.n_insns, tr.code().len(), tr.map);
}
