//! Differences between the AArch64 and RISC-V 64 Linux user ABIs that the system call layer
//! converts. Kept host independent so it is unit-tested everywhere.

// arm64 <-> asm-generic open flag bits that differ
pub const A64_O_DIRECTORY: u64 = 0o40000;
pub const A64_O_NOFOLLOW: u64 = 0o100000;
pub const A64_O_DIRECT: u64 = 0o200000;
pub const A64_O_LARGEFILE: u64 = 0o400000;
pub const GEN_O_DIRECT: u64 = 0o40000;
pub const GEN_O_LARGEFILE: u64 = 0o100000;
pub const GEN_O_DIRECTORY: u64 = 0o200000;
pub const GEN_O_NOFOLLOW: u64 = 0o400000;
const DIFF_MASK: u64 = 0o740000;

pub fn open_flags_to_host(f: u64) -> u64 {
    let mut r = f & !DIFF_MASK;
    if f & A64_O_DIRECTORY != 0 {
        r |= GEN_O_DIRECTORY;
    }
    if f & A64_O_NOFOLLOW != 0 {
        r |= GEN_O_NOFOLLOW;
    }
    if f & A64_O_DIRECT != 0 {
        r |= GEN_O_DIRECT;
    }
    if f & A64_O_LARGEFILE != 0 {
        r |= GEN_O_LARGEFILE;
    }
    r
}

pub fn open_flags_to_guest(f: u64) -> u64 {
    let mut r = f & !DIFF_MASK;
    if f & GEN_O_DIRECTORY != 0 {
        r |= A64_O_DIRECTORY;
    }
    if f & GEN_O_NOFOLLOW != 0 {
        r |= A64_O_NOFOLLOW;
    }
    if f & GEN_O_DIRECT != 0 {
        r |= A64_O_DIRECT;
    }
    if f & GEN_O_LARGEFILE != 0 {
        r |= A64_O_LARGEFILE;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_flags_roundtrip() {
        for f in [0u64, 0o40000, 0o100000, 0o200000, 0o400000, 0o740000 | 0o1101] {
            assert_eq!(open_flags_to_guest(open_flags_to_host(f)), f);
        }
        assert_eq!(open_flags_to_host(A64_O_DIRECTORY), GEN_O_DIRECTORY);
    }
}
