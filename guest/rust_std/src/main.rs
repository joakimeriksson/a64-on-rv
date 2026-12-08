//! A Rust std program (static musl when built for aarch64-unknown-linux-musl): allocation,
//! formatting, collections, trait objects, sorting, panics caught with catch_unwind (the
//! unwinder runs translated too), environment and file I/O.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{Read, Write};

trait Shape {
    fn area(&self) -> u64;
    fn name(&self) -> String;
}
struct Rect(u64, u64);
struct Square(u64);
impl Shape for Rect {
    fn area(&self) -> u64 {
        self.0 * self.1
    }
    fn name(&self) -> String {
        format!("rect {}x{}", self.0, self.1)
    }
}
impl Shape for Square {
    fn area(&self) -> u64 {
        self.0 * self.0
    }
    fn name(&self) -> String {
        format!("square {}", self.0)
    }
}

fn collatz_len(mut n: u64) -> u32 {
    let mut k = 0;
    while n != 1 {
        n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 };
        k += 1;
    }
    k
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    println!("args: {:?}", args);

    let shapes: Vec<Box<dyn Shape>> = vec![Box::new(Rect(3, 4)), Box::new(Square(5)), Box::new(Rect(10, 2))];
    for s in &shapes {
        println!("{} has area {}", s.name(), s.area());
    }

    let mut words: BTreeMap<String, usize> = BTreeMap::new();
    let text = "the quick brown fox jumps over the lazy dog the end";
    for w in text.split_whitespace() {
        *words.entry(w.to_string()).or_insert(0) += 1;
    }
    println!("word counts: {:?}", words);

    let mut v: Vec<i64> = (0..5000).map(|i| (i * 7919 % 10007) as i64 - 5000).collect();
    v.sort_unstable();
    let s: i64 = v.iter().step_by(100).sum();
    println!("sorted sample sum {}, min {}, max {}", s, v[0], v[v.len() - 1]);

    let best = (1..20000u64).max_by_key(|&n| collatz_len(n)).unwrap();
    println!("longest collatz below 20000: {} ({} steps)", best, collatz_len(best));

    let mut out = String::new();
    for i in 0..5 {
        write!(out, "{:>4}|{:<6}|{:08x}|{:+}|{:e} ", i * 37, i, i * 0xdead, i as i64 - 2, 1234u32 * i).unwrap();
    }
    println!("{}", out.trim_end());
    println!("parsed: {:?}", "12345 -77 0x1f nope".split(' ').map(|t| t.parse::<i32>().ok()).collect::<Vec<_>>());

    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(|| {
        let v: Vec<u32> = Vec::new();
        v[3]
    });
    println!("caught panic: {}", r.is_err());

    let path = std::env::temp_dir().join(format!("a64rv-rust-std-{}.txt", std::process::id()));
    {
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "written by rust_std").unwrap();
    }
    let mut back = String::new();
    std::fs::File::open(&path).unwrap().read_to_string(&mut back).unwrap();
    std::fs::remove_file(&path).unwrap();
    println!("file round trip: {:?}", back.trim());
    std::process::exit(7);
}
