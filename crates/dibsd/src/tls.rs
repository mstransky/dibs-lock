//! TLS for the client port: `--tls-cert` and `--tls-key` (PEM), and `--tls-client-ca` to also require a client
//! certificate signed by that CA (mutual TLS).

use std::path::Path;
use std::sync::Arc;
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
