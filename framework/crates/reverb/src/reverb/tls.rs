//! Serving connections over TLS, as `wss://` and `https://`.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::serve::Listener;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::config::reverb::Tls;

/// How long a connection may take to finish its TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How many connections that finished their handshake may wait for the server to accept them.
const BACKLOG: usize = 1024;

/// Reads the certificate chain and private key that `tls` names, resolving relative paths
/// against `base`.
pub(super) fn config(tls: &Tls, base: &Path) -> crate::Result<Arc<ServerConfig>> {
    use crate::ErrorContext as _;

    crate::tls::install_crypto_provider();
    let certificate = base.join(&tls.certificate);
    let chain = CertificateDer::pem_file_iter(&certificate)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .with_context(|| format!("failed to read the TLS certificate `{}`", certificate.display()))?;
    if chain.is_empty() {
        return Err(crate::Error::msg(format!(
            "`{}` holds no TLS certificate",
            certificate.display()
        )));
    }
    let key = match &tls.key {
        Some(key) => {
            let key = base.join(key);
            PrivateKeyDer::from_pem_file(&key)
                .with_context(|| format!("failed to read the TLS private key `{}`", key.display()))?
        }
        None => PrivateKeyDer::from_pem_file(&certificate).with_context(|| {
            format!(
                "`{}` holds no private key; set `REVERB_SERVER_TLS_KEY` to the key's file",
                certificate.display()
            )
        })?,
    };

    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("the TLS certificate and private key don't belong together")?;
    // Browsers open WebSockets over HTTP/1.1...
    config.alpn_protocols = vec![b"http/1.1".to_vec()];

    Ok(Arc::new(config))
}

/// Accepts TCP connections and finishes each one's TLS handshake in its own task, so a slow
/// handshake never holds up the next connection.
pub(super) struct TlsListener {
    accepted: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

impl TlsListener {
    pub(super) fn new(mut listener: TcpListener, config: Arc<ServerConfig>) -> io::Result<Self> {
        let local = listener.local_addr()?;
        let acceptor = TlsAcceptor::from(config);
        let (sender, accepted) = mpsc::channel(BACKLOG);
        tokio::spawn(async move {
            loop {
                // Stop listening once the server stops accepting...
                let (stream, address) = tokio::select! {
                    () = sender.closed() => return,
                    accepted = Listener::accept(&mut listener) => accepted,
                };
                let _ = stream.set_nodelay(true);
                let acceptor = acceptor.clone();
                let sender = sender.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                        let _ = sender.send((stream, address)).await;
                    }
                });
            }
        });

        Ok(Self { accepted, local })
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        self.accepted
            .recv()
            .await
            .expect("the accepting task runs until the listener drops")
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERTIFICATE: &str = include_str!("testdata/localhost.pem");
    const KEY: &str = include_str!("testdata/localhost-key.pem");

    #[test]
    fn reads_the_key_from_its_own_file_or_the_certificates() {
        let directory = std::env::temp_dir().join(format!("reverb-tls-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("localhost.pem"), CERTIFICATE).unwrap();
        std::fs::write(directory.join("localhost-key.pem"), KEY).unwrap();
        std::fs::write(directory.join("combined.pem"), format!("{CERTIFICATE}{KEY}")).unwrap();
        let tls = |certificate: &str, key: Option<&str>| Tls {
            certificate: certificate.into(),
            key: key.map(Into::into),
        };

        assert!(config(&tls("localhost.pem", Some("localhost-key.pem")), &directory).is_ok());
        assert!(config(&tls("combined.pem", None), &directory).is_ok());
        let error = config(&tls("localhost.pem", None), &directory).unwrap_err().to_string();
        assert!(error.contains("set `REVERB_SERVER_TLS_KEY`"), "{error}");
        let error = config(&tls("missing.pem", None), &directory).unwrap_err().to_string();
        assert!(error.contains("failed to read the TLS certificate"), "{error}");

        std::fs::remove_dir_all(directory).unwrap();
    }
}
