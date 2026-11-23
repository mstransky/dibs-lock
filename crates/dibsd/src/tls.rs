//! TLS for the client port: `--tls-cert` and `--tls-key` (PEM), and `--tls-client-ca` to also require a client
//! certificate signed by that CA (mutual TLS).

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{
    crypto::ring::default_provider, server::WebPkiClientVerifier, RootCertStore, ServerConfig,
};

fn certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let v: Vec<_> = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if v.is_empty() {
        return Err(format!("{}: no certificate found", path.display()));
    }
    Ok(v)
}

/// A TLS server configuration from PEM files. Errors name the file, so a wrong path or a mismatched key is clear at
/// startup rather than at the first connection.
pub fn server_config(
    cert: &Path,
    key: &Path,
    client_ca: Option<&Path>,
) -> Result<Arc<ServerConfig>, String> {
    let chain = certs(cert)?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    let provider = Arc::new(default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let builder = match client_ca {
        None => builder.with_no_client_auth(),
        Some(ca) => {
            let mut roots = RootCertStore::empty();
            for c in certs(ca)? {
                roots.add(c).map_err(|e| format!("{}: {e}", ca.display()))?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|e| format!("{}: {e}", ca.display()))?;
            builder.with_client_cert_verifier(verifier)
        }
    };
    builder
        .with_single_cert(chain, key)
        .map(Arc::new)
        .map_err(|e| format!("{}: {e}", cert.display()))
}

/// Mutual TLS between nodes: one certificate and key (valid as server and client for the host in `--peers`) and the
/// CA every node's certificate is signed by.
pub fn peer_tls(
    cert: &Path,
    key: &Path,
    ca: &Path,
) -> Result<(tokio_rustls::TlsAcceptor, tokio_rustls::TlsConnector), String> {
    use tokio_rustls::rustls::ClientConfig;
    let server = server_config(cert, key, Some(ca))?;
    let mut roots = RootCertStore::empty();
    for c in certs(ca)? {
        roots.add(c).map_err(|e| format!("{}: {e}", ca.display()))?;
    }
    let client = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_client_auth_cert(
            certs(cert)?,
            PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?,
        )
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    Ok((
        tokio_rustls::TlsAcceptor::from(server),
        tokio_rustls::TlsConnector::from(Arc::new(client)),
    ))
}

/// The acceptor for the client port; `current()` is what a new connection should use.
#[derive(Clone)]
pub struct SharedAcceptor(Arc<RwLock<tokio_rustls::TlsAcceptor>>);

impl SharedAcceptor {
    pub fn new(a: tokio_rustls::TlsAcceptor) -> Self {
        Self(Arc::new(RwLock::new(a)))
    }

    pub fn current(&self) -> tokio_rustls::TlsAcceptor {
        self.0.read().unwrap().clone()
    }

    pub fn replace(&self, a: tokio_rustls::TlsAcceptor) {
        *self.0.write().unwrap() = a;
    }
}

/// What a file looked like the last time we read it. A missing file counts as a change from a present one.
fn stamp(paths: &[PathBuf]) -> Vec<Option<(SystemTime, u64)>> {
    paths
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p).ok()?;
            Some((m.modified().ok()?, m.len()))
        })
        .collect()
}

/// Run `reload` when one of `paths` changes (checked every `every`) and on SIGHUP where there is one. `reload` builds
/// the new configuration and swaps it in; an `Err` leaves the old one in place. `done(ok)` is told each time, for the
/// metrics. A change is tried once: a half-written or mismatched pair is retried when a file changes again, which is
/// what happens when the rest of the pair arrives.
pub fn watch(
    paths: Vec<PathBuf>,
    every: Duration,
    what: &'static str,
    reload: impl Fn() -> Result<(), String> + Send + 'static,
    done: impl Fn(bool) + Send + 'static,
) {
    tokio::spawn(async move {
        let mut seen = stamp(&paths);
        #[cfg(unix)]
        let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
        loop {
            #[cfg(unix)]
            let forced = {
                let hup_fired = async {
                    match hup.as_mut() {
                        Some(h) => h.recv().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    _ = tokio::time::sleep(every) => false,
                    _ = hup_fired => true,
                }
            };
            #[cfg(not(unix))]
            let forced = {
                tokio::time::sleep(every).await;
                false
            };
            let now = stamp(&paths);
            if !forced && now == seen {
                continue;
            }
            seen = now;
            match reload() {
                Ok(()) => {
                    eprintln!("dibsd: reloaded {what}");
                    done(true);
                }
                Err(e) => {
                    eprintln!("dibsd: {what} not reloaded, keeping the old one: {e}");
                    done(false);
                }
            }
        }
    });
}
