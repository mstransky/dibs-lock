#![forbid(unsafe_code)]
//! `dibs-conformance <dibsd-path> [fixture-dir]` (default dir: `conformance`).

use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dibsd) = args.next().map(PathBuf::from) else {
        eprintln!("usage: dibs-conformance <dibsd-path> [fixture-dir]");
        std::process::exit(2);
    };
    let dir = args
        .next()
        .map_or_else(|| "conformance".into(), PathBuf::from);
    let failures = dibs_conformance::run_dir(&dibsd, &dir, |p, ok| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        println!("{} {name}", if ok { "PASS" } else { "FAIL" });
    });
    for f in &failures {
        eprintln!("\n{f}");
    }
    if failures.is_empty() {
        println!("all fixtures passed");
    } else {
        eprintln!("\n{} fixture(s) failed", failures.len());
        std::process::exit(1);
    }
}
