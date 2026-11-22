//! What a connection needs beyond an address: the secret from the server's `--auth-file` (sent as the first request)
//! and TLS. Set once at startup from flags and environment, then used by every connection the command opens.

use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::Value;
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long a TLS connection waits for a read before it looks for something to write.
const POLL: Duration = Duration::from_millis(20);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Security {
    secret: Option<String>,
    ca: Option<String>,
    tls: Option<Arc<ClientConfig>>,
}

static SECURITY: OnceLock<Security> = OnceLock::new();

fn current() -> &'static Security {
    SECURITY.get_or_init(Security::default)
}

/// The secret to send first, if any.
pub fn secret() -> Option<&'static str> {
    current().secret.as_deref()
}

/// Hand the secret and the CA to a child process (`--hold`), so an SDK in it connects the same way.
pub fn export(cmd: &mut Command) {
    let s = current();
    if let Some(secret) = &s.secret {
        cmd.env("DIBS_SECRET", secret);
    }
    if let Some(ca) = &s.ca {
        cmd.env("DIBS_TLS_CA", ca);
    }
}

fn certs(path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let v: Vec<_> = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("{path}: {e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{path}: {e}"))?;
    if v.is_empty() {
        return Err(format!("{path}: no certificate found"));
    }
    Ok(v)
}

/// Read `--secret-file`, `--tls-ca`, `--tls-cert` and `--tls-key` (falling back to `$DIBS_SECRET` and `$DIBS_TLS_CA`).
pub fn configure(flag: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let secret = match flag("secret-file") {
        Some(f) => {
            let text = std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?;
            Some(text.trim().to_owned()).filter(|s| !s.is_empty())
        }
        None => env("DIBS_SECRET"),
    };
    let ca = flag("tls-ca").or_else(|| env("DIBS_TLS_CA"));
    let (cert, key) = (flag("tls-cert"), flag("tls-key"));
    if cert.is_some() != key.is_some() {
        return Err("--tls-cert and --tls-key go together".into());
    }
    let tls = match &ca {
        None if cert.is_some() => return Err("--tls-cert needs --tls-ca".into()),
        None => None,
        Some(ca) => {
            let mut roots = RootCertStore::empty();
            for c in certs(ca)? {
                roots.add(c).map_err(|e| format!("{ca}: {e}"))?;
            }
            let b = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots);
            let cfg = match (&cert, &key) {
                (Some(c), Some(k)) => b
                    .with_client_auth_cert(
                        certs(c)?,
                        PrivateKeyDer::from_pem_file(k).map_err(|e| format!("{k}: {e}"))?,
                    )
                    .map_err(|e| format!("{c}: {e}"))?,
                _ => b.with_no_client_auth(),
            };
            Some(Arc::new(cfg))
        }
    };
    let _ = SECURITY.set(Security { secret, ca, tls });
    Ok(())
}

/// A TCP connection to `addr`, over TLS if configured: the way to write to it and the lines it sends back.
pub fn open(addr: &str) -> io::Result<(Box<dyn Write + Send>, Receiver<Value>)> {
    let mut s = TcpStream::connect(addr)?;
    s.set_nodelay(true)?;
    let (tx, rx) = channel();
    let Some(cfg) = &current().tls else {
        let rd = s.try_clone()?;
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in io::BufReader::new(rd).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        return Ok((Box::new(s), rx));
    };
    let host = addr
        .rsplit_once(':')
        .map_or(addr, |(h, _)| h)
        .trim_matches(['[', ']']);
    let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let mut conn = ClientConnection::new(cfg.clone(), name).map_err(io::Error::other)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut s)?;
    }
    s.set_read_timeout(Some(POLL))?;
    let (wtx, wrx) = channel();
    std::thread::spawn(move || io_loop(StreamOwned::new(conn, s), wrx, tx));
    Ok((Box::new(ChanWriter(wtx)), rx))
}

/// A TLS stream cannot be split between a reader and a writer, so one thread owns it: it writes what the caller sent
/// and otherwise reads with a short timeout.
fn io_loop(
    mut s: StreamOwned<ClientConnection, TcpStream>,
    wrx: Receiver<Vec<u8>>,
    tx: Sender<Value>,
) {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 8192]);
    loop {
        loop {
            match wrx.try_recv() {
                Ok(b) => {
                    if write_all(&mut s, &b).is_err() {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match s.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(i) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=i).collect();
                    if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                        if tx.send(v).is_err() {
                            return;
                        }
                    }
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}

fn write_all(s: &mut StreamOwned<ClientConnection, TcpStream>, mut b: &[u8]) -> io::Result<()> {
    let retry = |k: ErrorKind| {
        matches!(
            k,
            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
        )
    };
    while !b.is_empty() {
        match s.write(b) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => b = &b[n..],
            Err(e) if retry(e.kind()) => {}
            Err(e) => return Err(e),
        }
    }
    loop {
        match s.flush() {
            Err(e) if retry(e.kind()) => {}
            r => return r,
        }
    }
}

struct ChanWriter(Sender<Vec<u8>>);

impl Write for ChanWriter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.send(b.to_vec()).map_err(|_| ErrorKind::BrokenPipe)?;
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
