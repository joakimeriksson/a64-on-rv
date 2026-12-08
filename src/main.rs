#[cfg(all(target_arch = "riscv64", target_os = "linux"))]
fn main() {
    a64rv::linux::main();
}

#[cfg(not(all(target_arch = "riscv64", target_os = "linux")))]
fn main() {
    eprintln!("a64rv: the runtime only works on riscv64 Linux; on this host only the tests run (cargo test)");
    std::process::exit(1);
}
