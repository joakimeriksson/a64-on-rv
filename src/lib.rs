//! a64-on-rv: run AArch64 Linux user programs on RISC-V 64 Linux by translating their code
//! to RISC-V at run time and passing their system calls to the host kernel.
//!
//! The decoder, translator, assembler and the small RISC-V simulator build on any host, so
//! they can be unit-tested anywhere; the runtime (`linux`) only builds for riscv64 Linux.

pub mod a64;
pub mod abi;
pub mod elf;
pub mod rv;
pub mod state;
pub mod translate;
mod vtrans;

#[cfg(all(target_arch = "riscv64", target_os = "linux"))]
pub mod linux;
