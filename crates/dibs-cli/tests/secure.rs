//! The `dibs` binary against a `dibsd` that wants a secret and/or TLS.

use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const DIBS: &str = env!("CARGO_BIN_EXE_dibs");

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
    let profile_dir = Path::new(DIBS).parent().expect("profile dir");
    profile_dir.join(format!("dibsd{}", std::env::consts::EXE_SUFFIX))
}

struct Server {
    child: Child,
    addr: String,
    _out: BufReader<std::process::ChildStdout>,
}

impl Server {
    fn start(args: &[&str]) -> Server {
        let mut child = Command::new(dibsd())
            .args(["--dev", "--listen", "127.0.0.1:0"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start dibsd");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let addr = line
            .trim()
            .strip_prefix("dibsd: listening on ")
            .unwrap_or_else(|| panic!("listening line, got {line:?}"))
            .to_owned();
        Server {
            child,
            addr,
            _out: out,
        }
    }

    fn dibs(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
        let o = Command::new(DIBS)
            .env_remove("DIBS_SECRET")
            .env_remove("DIBS_TLS_CA")
            .envs(env.iter().copied())
            .args(["--addr", &self.addr])
            .args(args)
            .output()
            .expect("run dibs");
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

struct Pki {
    dir: PathBuf,
    ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    client_cert: PathBuf,
    client_key: PathBuf,
    other_ca: PathBuf,
}

impl Drop for Pki {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn pki(tag: &str) -> Pki {
    let dir = std::env::temp_dir().join(format!("dibs-cli-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let new_ca = || {
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let k = KeyPair::generate().unwrap();
        let c = p.self_signed(&k).unwrap();
        (p, k, c)
    };
    let (ca_params, ca_key, ca_cert) = new_ca();
    let issuer = Issuer::from_params(&ca_params, &ca_key);
    let leaf = |names: Vec<String>, name: &str| {
        let mut p = CertificateParams::new(names).unwrap();
        p.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let k = KeyPair::generate().unwrap();
        let c = p.signed_by(&k, &issuer).unwrap();
        let (cp, kp) = (
            dir.join(format!("{name}.pem")),
            dir.join(format!("{name}.key")),
        );
        std::fs::write(&cp, c.pem()).unwrap();
        std::fs::write(&kp, k.serialize_pem()).unwrap();
        (cp, kp)
    };
    let (cert, key) = leaf(vec!["localhost".into(), "127.0.0.1".into()], "server");
    let (client_cert, client_key) = leaf(vec!["client".into()], "client");
    let ca = dir.join("ca.pem");
    std::fs::write(&ca, ca_cert.pem()).unwrap();
    let other_ca = dir.join("other-ca.pem");
    std::fs::write(&other_ca, new_ca().2.pem()).unwrap();
    Pki {
        dir,
        ca,
        cert,
        key,
        client_cert,
        client_key,
        other_ca,
    }
}

fn auth_file(dir: &Path) -> PathBuf {
    let f = dir.join("auth.txt");
    std::fs::write(&f, "s3cret-s3cret-s3cret alice team/\n").unwrap();
    std::fs::write(dir.join("secret.txt"), "s3cret-s3cret-s3cret\n").unwrap();
    f
}

#[test]
fn a_secret_from_a_file_or_the_environment_gets_in_and_none_or_a_wrong_one_does_not() {
    let p = pki("secret");
    let auth = auth_file(&p.dir);
    let srv = Server::start(&["--auth-file", s(&auth)]);
    let secret_file = p.dir.join("secret.txt");

    let (code, out, err) = srv.dibs(
        &[
            "--secret-file",
            s(&secret_file),
            "acquire",
            "team/1",
            "--actor",
            "alice",
        ],
        &[],
    );
    assert_eq!(code, 0, "{out} {err}");
    let (code, _, _) = srv.dibs(
        &["acquire", "team/2", "--actor", "alice"],
        &[("DIBS_SECRET", "s3cret-s3cret-s3cret")],
    );
    assert_eq!(code, 0);

    // Outside the credential's prefix: the server says forbidden.
    let (code, out, err) = srv.dibs(
        &["acquire", "other/1", "--actor", "alice"],
        &[("DIBS_SECRET", "s3cret-s3cret-s3cret")],
    );
    assert_eq!(code, 1, "{out} {err}");
    assert!(format!("{out}{err}").contains("forbidden"), "{out} {err}");

    let (code, out, err) = srv.dibs(
        &["status", "team/1"],
        &[("DIBS_SECRET", "not-the-secret-at-all")],
    );
    assert_eq!(code, 1, "{out} {err}");
    assert!(err.contains("refused the secret"), "{err}");

    let (code, out, err) = srv.dibs(&["acquire", "team/3", "--actor", "alice"], &[]);
    assert_eq!(code, 1, "{out} {err}");
    assert!(
        format!("{out}{err}").contains("unauthorized"),
        "{out} {err}"
    );
}

#[test]
fn a_tls_server_answers_a_client_with_its_ca_and_nobody_else() {
    let p = pki("tls");
    let srv = Server::start(&["--tls-cert", s(&p.cert), "--tls-key", s(&p.key)]);

    let (code, out, err) = srv.dibs(&["--tls-ca", s(&p.ca), "ping"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let (code, _, _) = srv.dibs(&["acquire", "t/1"], &[("DIBS_TLS_CA", s(&p.ca))]);
    assert_eq!(code, 0, "the CA from the environment works too");

    let (code, _, _) = srv.dibs(&["--tls-ca", s(&p.other_ca), "status", "t/1"], &[]);
    assert_eq!(code, 3, "a CA that did not sign the certificate");
    let (code, _, _) = srv.dibs(&["status", "t/1"], &[]);
    assert_eq!(code, 3, "a plain client");
}

#[test]
fn a_client_certificate_and_a_secret_work_together_over_tls() {
    let p = pki("both");
    let auth = auth_file(&p.dir);
    let srv = Server::start(&[
        "--tls-cert",
        s(&p.cert),
        "--tls-key",
        s(&p.key),
        "--tls-client-ca",
        s(&p.ca),
        "--auth-file",
        s(&auth),
    ]);
    let secret_file = p.dir.join("secret.txt");
    let tls = ["--tls-ca", s(&p.ca), "--secret-file", s(&secret_file)];

    let mut ok = tls.to_vec();
    ok.extend([
        "--tls-cert",
        s(&p.client_cert),
        "--tls-key",
        s(&p.client_key),
    ]);
    ok.extend(["acquire", "team/1", "--actor", "alice"]);
    let (code, out, err) = srv.dibs(&ok, &[]);
    assert_eq!(code, 0, "{out} {err}");

    let mut no_cert = tls.to_vec();
    no_cert.extend(["status", "team/1"]);
    let (code, _, _) = srv.dibs(&no_cert, &[]);
    assert_eq!(code, 3, "the server wants a client certificate");
}

#[test]
fn a_rate_limited_request_is_waited_out_and_sent_again() {
    // One request at once, then five a second: `acquire --hold` sends several in a row on one connection.
    let srv = Server::start(&["--max-requests-per-sec", "5", "--request-burst", "1"]);
    // The held command is the test binary itself: `dibs` need not be on the PATH.
    let (code, out, err) = srv.dibs(&["acquire", "r/1", "--hold", "--", DIBS, "--version"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(
        !format!("{out}{err}").contains("rate_limited"),
        "{out} {err}"
    );
}
