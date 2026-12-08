//! ELF64 parsing (little-endian, AArch64) for the loader. Host independent.

pub const ET_EXEC: u16 = 2;
pub const ET_DYN: u16 = 3;
pub const EM_AARCH64: u16 = 183;
pub const PT_LOAD: u32 = 1;
pub const PT_INTERP: u32 = 3;
pub const PT_PHDR: u32 = 6;
pub const PT_TLS: u32 = 7;
pub const PT_GNU_STACK: u32 = 0x6474_e551;
pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

#[derive(Clone, Debug)]
pub struct Phdr {
    pub p_type: u32,
    pub flags: u32,
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
}

#[derive(Clone, Debug)]
pub struct Elf {
    pub e_type: u16,
    pub entry: u64,
    pub phoff: u64,
    pub phentsize: u16,
    pub phnum: u16,
    pub phdrs: Vec<Phdr>,
    pub interp: Option<String>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

impl Elf {
    /// Parse the ELF header and program headers. `head` must hold the start of the file
    /// including the program header table; `read_at` is used for PT_INTERP.
    pub fn parse(head: &[u8], read_at: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Result<Elf, String> {
        if head.len() < 64 || &head[0..4] != b"\x7fELF" {
            return Err("not an ELF file".into());
        }
        if head[4] != 2 || head[5] != 1 {
            return Err("not a 64-bit little-endian ELF file".into());
        }
        let e_type = u16_at(head, 16).unwrap();
        let machine = u16_at(head, 18).unwrap();
        if machine != EM_AARCH64 {
            return Err(format!("not an AArch64 program (e_machine {machine})"));
        }
        if e_type != ET_EXEC && e_type != ET_DYN {
            return Err(format!("not an executable (e_type {e_type})"));
        }
        let entry = u64_at(head, 24).unwrap();
        let phoff = u64_at(head, 32).unwrap();
        let phentsize = u16_at(head, 54).unwrap();
        let phnum = u16_at(head, 56).unwrap();
        if phentsize as usize != 56 {
            return Err("bad program header size".into());
        }
        let table = match head.get(phoff as usize..phoff as usize + phnum as usize * 56) {
            Some(t) => t.to_vec(),
            None => read_at(phoff, phnum as usize * 56).ok_or("cannot read program headers")?,
        };
        let mut phdrs = Vec::new();
        for k in 0..phnum as usize {
            let p = &table[k * 56..];
            phdrs.push(Phdr {
                p_type: u32_at(p, 0).unwrap(),
                flags: u32_at(p, 4).unwrap(),
                offset: u64_at(p, 8).unwrap(),
                vaddr: u64_at(p, 16).unwrap(),
                filesz: u64_at(p, 32).unwrap(),
                memsz: u64_at(p, 40).unwrap(),
                align: u64_at(p, 48).unwrap(),
            });
        }
        let mut interp = None;
        if let Some(p) = phdrs.iter().find(|p| p.p_type == PT_INTERP) {
            let b = read_at(p.offset, p.filesz as usize).ok_or("cannot read PT_INTERP")?;
            let s = b.split(|&c| c == 0).next().unwrap_or(&[]);
            interp = Some(String::from_utf8_lossy(s).into_owned());
        }
        Ok(Elf { e_type, entry, phoff, phentsize, phnum, phdrs, interp })
    }

    pub fn loads(&self) -> impl Iterator<Item = &Phdr> {
        self.phdrs.iter().filter(|p| p.p_type == PT_LOAD)
    }

    /// Lowest and highest (exclusive) virtual address covered by PT_LOAD segments.
    pub fn span(&self) -> (u64, u64) {
        let lo = self.loads().map(|p| p.vaddr).min().unwrap_or(0);
        let hi = self.loads().map(|p| p.vaddr + p.memsz).max().unwrap_or(0);
        (lo, hi)
    }

    /// Virtual address of the program headers once loaded (for AT_PHDR), before the load bias.
    pub fn phdr_vaddr(&self) -> Option<u64> {
        if let Some(p) = self.phdrs.iter().find(|p| p.p_type == PT_PHDR) {
            return Some(p.vaddr);
        }
        self.loads()
            .find(|p| p.offset <= self.phoff && self.phoff + self.phnum as u64 * 56 <= p.offset + p.filesz)
            .map(|p| p.vaddr + (self.phoff - p.offset))
    }
}
