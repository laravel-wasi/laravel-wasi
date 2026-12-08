//! Opt-in TLS 1.2/1.3 termination (`rustls` + `ring` + `tokio-rustls`).
//!
//! Cleartext HTTP/1.1 connections never touch this module. When `--tls-cert` and `--tls-key` are
//! provided, accepted TCP sockets negotiate ALPN `h2` (falling back to `http/1.1`) under a
//! bounded concurrency semaphore and handshake timeout.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;
use wasmtime::{Result, bail};

/// Maximum concurrent in-flight TLS handshakes per worker thread.
pub(crate) const MAX_CONCURRENT_HANDSHAKES: usize = 128;

/// Upper bound on TLS handshake duration even if `--read-timeout-ms` is larger or disabled.
pub(crate) const MAX_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Loads a PEM certificate chain and private key and constructs a [`TlsAcceptor`] advertising
/// ALPN `h2` with `http/1.1` fallback.
pub(crate) fn load_acceptor(cert_path: &Path, key_path: &Path) -> Result<TlsAcceptor> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| wasmtime::format_err!("failed to open TLS cert {}: {e}", cert_path.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| {
            wasmtime::format_err!("failed to parse TLS cert {}: {e}", cert_path.display())
        })?;
    if certs.is_empty() {
        bail!(
            "TLS certificate file {} contained no certificates",
            cert_path.display()
        );
    }

    let key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| {
        wasmtime::format_err!("failed to load TLS private key {}: {e}", key_path.display())
    })?;

    // `ring` is our chosen zero-C/CMake TLS provider; rustls >= 0.23.48 deprecates it in favor of aws-lc-rs.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| wasmtime::format_err!("failed to configure TLS versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| {
            wasmtime::format_err!(
                "TLS cert {} and key {} do not match or are invalid: {e}",
                cert_path.display(),
                key_path.display()
            )
        })?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Builds an optional [`TlsAcceptor`] from `(--tls-cert, --tls-key)`.
pub(crate) fn from_paths(cert: Option<&Path>, key: Option<&Path>) -> Result<Option<TlsAcceptor>> {
    match (cert, key) {
        (None, None) => Ok(None),
        (Some(cert), Some(key)) => load_acceptor(cert, key).map(Some),
        (Some(_), None) => bail!("--tls-cert requires --tls-key (or LARAVEL_WASI_TLS_KEY)"),
        (None, Some(_)) => bail!("--tls-key requires --tls-cert (or LARAVEL_WASI_TLS_CERT)"),
    }
}

/// Computes the bounded handshake timeout from the configured HTTP read timeout.
pub(crate) fn handshake_timeout(read_timeout: Duration) -> Duration {
    if read_timeout.is_zero() {
        MAX_HANDSHAKE_TIMEOUT
    } else {
        read_timeout.min(MAX_HANDSHAKE_TIMEOUT)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct EphemeralCert {
        pub(crate) dir: PathBuf,
        pub(crate) cert_path: PathBuf,
        pub(crate) key_path: PathBuf,
    }

    impl Drop for EphemeralCert {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub(crate) fn generate_ephemeral_cert(label: &str) -> EphemeralCert {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-tls-test-{label}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp cert dir");
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        let status = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
                "-days",
                "1",
                "-nodes",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
            ])
            .output()
            .expect("spawn openssl");
        assert!(
            status.status.success(),
            "openssl failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        EphemeralCert {
            dir,
            cert_path,
            key_path,
        }
    }

    #[test]
    fn loads_valid_pem_cert_and_key_with_h2_and_http11_alpn() {
        let cert = generate_ephemeral_cert("valid");
        let acceptor = from_paths(Some(&cert.cert_path), Some(&cert.key_path))
            .expect("valid cert/key should load")
            .expect("acceptor should be Some");
        assert_eq!(
            acceptor.config().alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
    }

    #[test]
    fn rejects_half_configured_or_mismatched_tls_paths() {
        let cert_a = generate_ephemeral_cert("a");
        let cert_b = generate_ephemeral_cert("b");
        assert!(from_paths(None, None).unwrap().is_none());
        assert!(from_paths(Some(&cert_a.cert_path), None).is_err());
        assert!(from_paths(None, Some(&cert_a.key_path)).is_err());
        assert!(from_paths(Some(&cert_a.cert_path), Some(&cert_b.key_path)).is_err());
    }
}
