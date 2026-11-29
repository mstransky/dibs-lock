use dibs_conformance::{run_dir, run_file};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `DIBSD_BIN` if set, else build `dibsd` and use the one in the test's own
/// target directory.
fn dibsd() -> PathBuf {
    if let Some(p) = std::env::var_os("DIBSD_BIN") {
        return p.into();
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let st = Command::new(cargo)
        .args(["build", "-p", "dibsd", "--features", "fault-injection"])
        .status()
        .expect("run cargo build -p dibsd");
    assert!(st.success(), "cargo build -p dibsd failed");
    // Next to the binary cargo built for this test crate. (The test executable itself can be under `build/`
    // in a newer cargo, so its parent directories say nothing.)
    let profile_dir = Path::new(env!("CARGO_BIN_EXE_dibs-conformance"))
        .parent()
        .expect("profile dir");
    profile_dir.join(format!("dibsd{}", std::env::consts::EXE_SUFFIX))
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance")
}

#[test]
fn all_fixtures_pass() {
    let failures = run_dir(&dibsd(), &fixture_dir(), |p, ok| {
        eprintln!("{} {}", if ok { "PASS" } else { "FAIL" }, p.display());
    });
    if !failures.is_empty() {
        let msg: Vec<String> = failures.iter().map(ToString::to_string).collect();
        panic!(
            "{} fixture(s) failed:\n{}",
            failures.len(),
            msg.join("\n\n")
        );
    }
}

/// `conformance/ha/`: files marked `{"cluster":true}` run against three nodes.
#[test]
fn all_ha_fixtures_pass() {
    let dir = fixture_dir().join("ha");
    let failures = run_dir(&dibsd(), &dir, |p, ok| {
        eprintln!("{} {}", if ok { "PASS" } else { "FAIL" }, p.display());
    });
    if !failures.is_empty() {
        let msg: Vec<String> = failures.iter().map(ToString::to_string).collect();
        panic!(
            "{} HA fixture(s) failed:
{}",
            failures.len(),
            msg.join(
                "

"
            )
        );
    }
}

#[test]
fn mismatch_is_reported_readably() {
    let dir = std::env::temp_dir().join(format!("dibs-conf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("bad.ndjson");
    let acquire = r#"{"conn":"a","send":{"id":1,"op":"acquire","key":"k","actor":{"id":"a","kind":"human"},"window_ms":1000}}"#;
    let expect = r#"{"conn":"a","expect":{"id":1,"result":"queued"}}"#;
    std::fs::write(&f, format!("{acquire}\n{expect}\n")).unwrap();
    let err = run_file(&dibsd(), &f).expect_err("must fail").to_string();
    assert!(err.contains("bad.ndjson line 2 (step 2)"), "{err}");
    assert!(
        err.contains("expected: ") && err.contains("actual:   "),
        "{err}"
    );
    assert!(err.contains("expected \"queued\", got \"owner\""), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn advance_refused_without_manual_clock() {
    let mut child = Command::new(dibsd())
        .arg("--dev")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .strip_prefix("dibsd: listening on 127.0.0.1:")
        .expect("first stdout line")
        .to_owned();
    assert_ne!(addr, "0", "the real port is printed");
    let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{addr}")).unwrap();
    s.write_all(b"{\"id\":1,\"op\":\"advance\",\"to\":5}\n")
        .unwrap();
    let mut r = String::new();
    BufReader::new(&s).read_line(&mut r).unwrap();
    assert!(r.contains("bad_request"), "{r}");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn manual_clock_requires_dev() {
    let out = Command::new(dibsd())
        .arg("--manual-clock")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
