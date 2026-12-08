//! Opt-in TLS 1.2/1.3 termination (`rustls` + `ring` + `tokio-rustls`) with per-tenant SNI
//! selection, atomic zero-downtime certificate hot-reload (`SIGHUP` + polling), and shared
//! QUIC/HTTP/3 TLS 1.3 configuration.
//!
//! Cleartext HTTP/1.1 connections never touch this module.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::ServerConfig;
use rustls::client::{verify_server_cert_signed_by_trust_anchor, verify_server_name};
use rustls::crypto::CryptoProvider;
use rustls::server::{ClientHello, ParsedCertificate, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, DnsName, PrivateKeyDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use tokio_rustls::TlsAcceptor;
use wasmtime::{Result, bail};

/// Maximum concurrent in-flight TLS handshakes per worker thread.
pub(crate) const MAX_CONCURRENT_HANDSHAKES: usize = 128;

/// Upper bound on TLS handshake duration even if `--read-timeout-ms` is larger or disabled.
pub(crate) const MAX_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Disk paths for one PEM certificate chain and private key pair.
#[derive(Debug, Clone)]
pub(crate) struct CertSource {
    pub(crate) cert_path: PathBuf,
    pub(crate) key_path: PathBuf,
}

type PairFingerprint = ([u8; 32], [u8; 32]);

struct RawCertPair {
    cert_pem: Vec<u8>,
    key_pem: Vec<u8>,
}

struct RawSnapshot {
    default: Option<(RawCertPair, PairFingerprint)>,
    sni: Vec<(String, RawCertPair, PairFingerprint)>,
    fingerprint: Vec<PairFingerprint>,
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn read_raw_pair(source: &CertSource) -> Result<RawCertPair> {
    let cert_pem = std::fs::read(&source.cert_path).map_err(|e| {
        wasmtime::format_err!(
            "failed to open TLS cert {}: {e}",
            source.cert_path.display()
        )
    })?;
    let key_pem = std::fs::read(&source.key_path).map_err(|e| {
        wasmtime::format_err!(
            "failed to load TLS private key {}: {e}",
            source.key_path.display()
        )
    })?;
    Ok(RawCertPair { cert_pem, key_pem })
}

fn read_der_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input
        .split_first()
        .ok_or_else(|| wasmtime::format_err!("truncated DER element"))?;
    let (&len_byte, rest) = rest
        .split_first()
        .ok_or_else(|| wasmtime::format_err!("truncated DER length"))?;
    let (len, rest) = if len_byte & 0x80 == 0 {
        (usize::from(len_byte), rest)
    } else {
        let count = usize::from(len_byte & 0x7f);
        if count == 0 || count > std::mem::size_of::<usize>() {
            bail!("unsupported DER length encoding");
        }
        if rest.len() < count {
            bail!("truncated DER long length");
        }
        let mut len = 0usize;
        for &b in &rest[..count] {
            len = (len << 8) | usize::from(b);
        }
        (len, &rest[count..])
    };
    if rest.len() < len {
        bail!("truncated DER value");
    }
    Ok((tag, &rest[..len], &rest[len..]))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_ascii_digits(bytes: &[u8]) -> Result<i64> {
    let s = std::str::from_utf8(bytes)
        .map_err(|_| wasmtime::format_err!("non-UTF8 bytes in X.509 certificate timestamp"))?;
    s.parse::<i64>()
        .map_err(|_| wasmtime::format_err!("invalid numeric field in X.509 certificate timestamp"))
}

fn parse_x509_time_unix(tag: u8, bytes: &[u8]) -> Result<i64> {
    let (year, rest) = match tag {
        // UTCTime: YYMMDDHHMMSSZ (RFC 5280 section 4.1.2.5.1)
        0x17 => {
            if bytes.len() != 13 || bytes[12] != b'Z' {
                bail!("unsupported X.509 UTCTime format");
            }
            let yy = parse_ascii_digits(&bytes[0..2])?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (year, &bytes[2..12])
        }
        // GeneralizedTime: YYYYMMDDHHMMSSZ (RFC 5280 section 4.1.2.5.2)
        0x18 => {
            if bytes.len() != 15 || bytes[14] != b'Z' {
                bail!("unsupported X.509 GeneralizedTime format");
            }
            let year = parse_ascii_digits(&bytes[0..4])?;
            (year, &bytes[4..14])
        }
        _ => bail!("unexpected ASN.1 tag 0x{tag:02x} for X.509 Time"),
    };
    let month = parse_ascii_digits(&rest[0..2])?;
    let day = parse_ascii_digits(&rest[2..4])?;
    let hour = parse_ascii_digits(&rest[4..6])?;
    let min = parse_ascii_digits(&rest[6..8])?;
    let sec = parse_ascii_digits(&rest[8..10])?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        bail!("out-of-range X.509 timestamp");
    }
    let days = days_from_civil(year, month, day);
    Ok(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn verify_cert_validity_window(
    cert: &CertificateDer<'_>,
    cert_path: &Path,
    is_leaf: bool,
) -> Result<()> {
    let (cert_tag, cert_body, _) = read_der_tlv(cert.as_ref()).map_err(|e| {
        wasmtime::format_err!("invalid DER certificate {}: {e}", cert_path.display())
    })?;
    if cert_tag != 0x30 {
        bail!("certificate {} is not a DER SEQUENCE", cert_path.display());
    }
    let (tbs_tag, mut tbs, _) = read_der_tlv(cert_body).map_err(|e| {
        wasmtime::format_err!("invalid TBSCertificate in {}: {e}", cert_path.display())
    })?;
    if tbs_tag != 0x30 {
        bail!(
            "TBSCertificate in {} is not a DER SEQUENCE",
            cert_path.display()
        );
    }
    if tbs.first() == Some(&0xa0) {
        let (_, _, rest) = read_der_tlv(tbs)?;
        tbs = rest;
    }
    // Skip serialNumber and signature AlgorithmIdentifier.
    for _ in 0..2 {
        let (_, _, rest) = read_der_tlv(tbs)?;
        tbs = rest;
    }
    let (_, issuer_bytes, rest) = read_der_tlv(tbs)?;
    let (val_tag, validity, rest) = read_der_tlv(rest)
        .map_err(|e| wasmtime::format_err!("missing Validity in {}: {e}", cert_path.display()))?;
    if val_tag != 0x30 {
        bail!("Validity in {} is not a DER SEQUENCE", cert_path.display());
    }
    if !is_leaf
        && let Ok((_, subject_bytes, _)) = read_der_tlv(rest)
        && issuer_bytes == subject_bytes
    {
        // Ignore bundled self-signed root anchors; clients validate against their own trust store.
        return Ok(());
    }
    let (start_tag, start_bytes, rest) = read_der_tlv(validity)?;
    let (end_tag, end_bytes, _) = read_der_tlv(rest)?;
    let not_before = parse_x509_time_unix(start_tag, start_bytes)?;
    let not_after = parse_x509_time_unix(end_tag, end_bytes)?;

    let now_u64 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let now = i64::try_from(now_u64).unwrap_or(i64::MAX);
    if now < not_before {
        bail!(
            "TLS certificate {} is not yet valid (notBefore={not_before}, now={now})",
            cert_path.display()
        );
    }
    if now > not_after {
        bail!(
            "TLS certificate {} has expired (notAfter={not_after}, now={now})",
            cert_path.display()
        );
    }
    Ok(())
}

fn verify_leaf_matches_host(leaf: &CertificateDer<'_>, host: &str, cert_path: &Path) -> Result<()> {
    let dns = DnsName::try_from(host.to_owned()).map_err(|e| {
        wasmtime::format_err!(
            "tenant TLS hostname {host:?} must be a DNS name (SNI does not carry IP literals; use --tls-cert/--tls-key for IP endpoints): {e}"
        )
    })?;
    let server_name = ServerName::DnsName(dns);
    let parsed = ParsedCertificate::try_from(leaf).map_err(|e| {
        wasmtime::format_err!(
            "failed to parse leaf TLS certificate {} for tenant {host:?}: {e}",
            cert_path.display()
        )
    })?;
    verify_server_name(&parsed, &server_name).map_err(|e| {
        wasmtime::format_err!(
            "TLS certificate {} is not valid for tenant hostname {host:?}: {e}",
            cert_path.display()
        )
    })?;
    Ok(())
}

fn load_certified_key_from_pem(
    raw: &RawCertPair,
    source: &CertSource,
    expected_host: Option<&str>,
    provider: &CryptoProvider,
) -> Result<Arc<CertifiedKey>> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&raw.cert_pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| {
            wasmtime::format_err!(
                "failed to parse TLS cert {}: {e}",
                source.cert_path.display()
            )
        })?;
    if certs.is_empty() {
        bail!(
            "TLS certificate file {} contained no certificates",
            source.cert_path.display()
        );
    }

    for (idx, cert) in certs.iter().enumerate() {
        verify_cert_validity_window(cert, &source.cert_path, idx == 0)?;
    }
    if certs.len() >= 2 {
        let mut roots = rustls::RootCertStore::empty();
        for cert in &certs[1..] {
            roots.add(cert.clone()).map_err(|e| {
                wasmtime::format_err!(
                    "invalid CA certificate in TLS chain {}: {e}",
                    source.cert_path.display()
                )
            })?;
        }
        let leaf = ParsedCertificate::try_from(&certs[0]).map_err(|e| {
            wasmtime::format_err!(
                "failed to parse leaf TLS certificate {}: {e}",
                source.cert_path.display()
            )
        })?;
        verify_server_cert_signed_by_trust_anchor(
            &leaf,
            &roots,
            &certs[1..],
            UnixTime::now(),
            provider.signature_verification_algorithms.all,
        )
        .map_err(|e| {
            wasmtime::format_err!(
                "TLS certificate chain in {} does not form a valid chain: {e}",
                source.cert_path.display()
            )
        })?;
    }
    if let Some(host) = expected_host {
        verify_leaf_matches_host(&certs[0], host, &source.cert_path)?;
    }

    let key = PrivateKeyDer::from_pem_slice(&raw.key_pem).map_err(|e| {
        wasmtime::format_err!(
            "failed to load TLS private key {}: {e}",
            source.key_path.display()
        )
    })?;
    let ck = CertifiedKey::from_der(certs, key, provider).map_err(|e| {
        wasmtime::format_err!(
            "TLS cert {} and key {} do not match or are invalid: {e}",
            source.cert_path.display(),
            source.key_path.display()
        )
    })?;
    ck.keys_match().map_err(|e| {
        wasmtime::format_err!(
            "TLS cert {} and key {} do not match: {e}",
            source.cert_path.display(),
            source.key_path.display()
        )
    })?;
    Ok(Arc::new(ck))
}

#[derive(Debug)]
struct CertStore {
    default: Option<(Arc<CertifiedKey>, PairFingerprint)>,
    sni: HashMap<String, (Arc<CertifiedKey>, PairFingerprint)>,
    fingerprint: Vec<PairFingerprint>,
}

/// Dynamic TLS certificate resolver supporting per-tenant SNI selection and atomic zero-downtime
/// hot-reload from disk.
#[derive(Debug)]
pub(crate) struct DynamicCertResolver {
    provider: Arc<CryptoProvider>,
    default_source: Option<CertSource>,
    sni_sources: Vec<(String, CertSource)>,
    store: RwLock<CertStore>,
}

impl DynamicCertResolver {
    fn new(
        provider: Arc<CryptoProvider>,
        default_source: Option<CertSource>,
        sni_sources: Vec<(String, CertSource)>,
    ) -> Result<Self> {
        let snapshot = Self::read_snapshot(default_source.as_ref(), &sni_sources)?;
        let initial = Self::parse_snapshot(
            &provider,
            default_source.as_ref(),
            &sni_sources,
            &snapshot,
            None,
        )?;
        Ok(Self {
            provider,
            default_source,
            sni_sources,
            store: RwLock::new(initial),
        })
    }

    fn read_snapshot(
        default_source: Option<&CertSource>,
        sni_sources: &[(String, CertSource)],
    ) -> Result<RawSnapshot> {
        let mut fingerprint = Vec::with_capacity(1 + sni_sources.len());
        let default = match default_source {
            Some(src) => {
                let raw = read_raw_pair(src)?;
                let fp = (sha256_bytes(&raw.cert_pem), sha256_bytes(&raw.key_pem));
                fingerprint.push(fp);
                Some((raw, fp))
            }
            None => None,
        };
        let mut sni = Vec::with_capacity(sni_sources.len());
        for (host, src) in sni_sources {
            let raw = read_raw_pair(src)?;
            let fp = (sha256_bytes(&raw.cert_pem), sha256_bytes(&raw.key_pem));
            fingerprint.push(fp);
            sni.push((host.clone(), raw, fp));
        }
        Ok(RawSnapshot {
            default,
            sni,
            fingerprint,
        })
    }

    fn parse_snapshot(
        provider: &CryptoProvider,
        default_source: Option<&CertSource>,
        sni_sources: &[(String, CertSource)],
        snapshot: &RawSnapshot,
        prev: Option<&CertStore>,
    ) -> Result<CertStore> {
        let default = match (default_source, snapshot.default.as_ref()) {
            (Some(src), Some((raw, fp))) => {
                let ck = if let Some((existing, prev_fp)) = prev.and_then(|p| p.default.as_ref())
                    && prev_fp == fp
                {
                    Arc::clone(existing)
                } else {
                    load_certified_key_from_pem(raw, src, None, provider)?
                };
                Some((ck, *fp))
            }
            _ => None,
        };
        let mut sni = HashMap::with_capacity(sni_sources.len());
        for ((host, src), (_, raw, fp)) in sni_sources.iter().zip(snapshot.sni.iter()) {
            let ck = if let Some((existing, prev_fp)) = prev.and_then(|p| p.sni.get(host))
                && prev_fp == fp
            {
                Arc::clone(existing)
            } else {
                load_certified_key_from_pem(raw, src, Some(host.as_str()), provider)?
            };
            sni.insert(host.clone(), (ck, *fp));
        }
        Ok(CertStore {
            default,
            sni,
            fingerprint: snapshot.fingerprint.clone(),
        })
    }

    /// Atomically reloads configured certificate/key pairs from disk (reusing unchanged pairs by
    /// per-pair SHA-256 fingerprint). On any error, the previous known-good store stays active.
    pub(crate) fn reload(&self) -> Result<()> {
        let snapshot = Self::read_snapshot(self.default_source.as_ref(), &self.sni_sources)?;
        let next = {
            let guard = self
                .store
                .read()
                .map_err(|_| wasmtime::format_err!("TLS cert store lock poisoned"))?;
            Self::parse_snapshot(
                &self.provider,
                self.default_source.as_ref(),
                &self.sni_sources,
                &snapshot,
                Some(&guard),
            )?
        };
        let mut guard = self
            .store
            .write()
            .map_err(|_| wasmtime::format_err!("TLS cert store lock poisoned"))?;
        *guard = next;
        Ok(())
    }

    /// Reads configured PEM files, compares SHA-256 content fingerprints, and atomically reloads
    /// changed pairs from those exact bytes. Returns `None` if nothing changed.
    pub(crate) fn reload_if_changed(&self) -> Option<Result<()>> {
        let snapshot = match Self::read_snapshot(self.default_source.as_ref(), &self.sni_sources) {
            Ok(snap) => snap,
            Err(err) => return Some(Err(err)),
        };
        let next = {
            let Ok(guard) = self.store.read() else {
                return Some(Err(wasmtime::format_err!("TLS cert store lock poisoned")));
            };
            if guard.fingerprint == snapshot.fingerprint {
                return None;
            }
            match Self::parse_snapshot(
                &self.provider,
                self.default_source.as_ref(),
                &self.sni_sources,
                &snapshot,
                Some(&guard),
            ) {
                Ok(store) => store,
                Err(err) => return Some(Err(err)),
            }
        };
        let Ok(mut guard) = self.store.write() else {
            return Some(Err(wasmtime::format_err!("TLS cert store lock poisoned")));
        };
        *guard = next;
        Some(Ok(()))
    }

    #[cfg(test)]
    fn resolve_for_host(&self, host: Option<&str>) -> Option<Arc<CertifiedKey>> {
        let guard = self.store.read().ok()?;
        if let Some(name) = host {
            let normalized = name.trim_end_matches('.');
            if let Some((ck, _)) = guard.sni.get(normalized) {
                return Some(Arc::clone(ck));
            }
            let lower = normalized.to_ascii_lowercase();
            if let Some((ck, _)) = guard.sni.get(&lower) {
                return Some(Arc::clone(ck));
            }
        }
        guard.default.as_ref().map(|(ck, _)| Arc::clone(ck))
    }
}

impl ResolvesServerCert for DynamicCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let guard = self.store.read().ok()?;
        if let Some(name) = client_hello.server_name() {
            let normalized = name.trim_end_matches('.');
            if let Some((ck, _)) = guard.sni.get(normalized) {
                return Some(Arc::clone(ck));
            }
            if normalized.bytes().any(|b| b.is_ascii_uppercase()) {
                let lower = normalized.to_ascii_lowercase();
                if let Some((ck, _)) = guard.sni.get(&lower) {
                    return Some(Arc::clone(ck));
                }
            }
        }
        guard.default.as_ref().map(|(ck, _)| Arc::clone(ck))
    }
}

/// Active TLS acceptor and its dynamic certificate reload handle.
#[derive(Clone)]
pub(crate) struct TlsBundle {
    pub(crate) acceptor: TlsAcceptor,
    pub(crate) reloader: Arc<DynamicCertResolver>,
}

impl TlsBundle {
    /// Builds a QUIC/HTTP/3 [`quinn::ServerConfig`] sharing the exact same
    /// [`DynamicCertResolver`] (per-tenant SNI + `SIGHUP`/polling hot-reload) as the TCP TLS
    /// acceptor.
    pub(crate) fn build_quic_server_config(
        &self,
        threads: usize,
        idle_timeout: Duration,
    ) -> Result<quinn::ServerConfig> {
        let cloned = Arc::clone(&self.reloader);
        let cert_resolver: Arc<dyn ResolvesServerCert> = cloned;
        let mut tls_config =
            ServerConfig::builder_with_provider(Arc::clone(&self.reloader.provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(|e| {
                    wasmtime::format_err!("failed to configure TLS 1.3 for QUIC/HTTP/3: {e}")
                })?
                .with_no_client_auth()
                .with_cert_resolver(cert_resolver);
        tls_config.max_early_data_size = 0;
        tls_config.alpn_protocols = vec![b"h3".to_vec()];
        let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls_config)
            .map_err(|e| wasmtime::format_err!("failed to build QUIC TLS server config: {e}"))?;
        let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
        let mut transport = quinn::TransportConfig::default();
        transport.max_concurrent_bidi_streams(128u32.into());
        if idle_timeout.is_zero() {
            transport.max_idle_timeout(None);
        } else if let Ok(timeout) =
            quinn::IdleTimeout::try_from(idle_timeout.max(Duration::from_secs(30)))
        {
            transport.max_idle_timeout(Some(timeout));
        }
        server_config.transport_config(Arc::new(transport));
        if threads > 1 {
            // Per-worker SO_REUSEPORT UDP sockets hash by 4-tuple; advertise
            // disable_active_migration (RFC 9000) so clients reconnect cleanly instead of
            // hitting another worker after a NAT rebind.
            server_config.migration(false);
        }
        Ok(server_config)
    }
}

/// Builds an optional [`TlsBundle`] from optional global `(tls_cert, tls_key)` and optional
/// per-tenant SNI `(host, cert_path, key_path)` pairs.
pub(crate) fn from_config(
    cert: Option<&Path>,
    key: Option<&Path>,
    tenant_certs: &[(String, PathBuf, PathBuf)],
) -> Result<Option<TlsBundle>> {
    let default_source = match (cert, key) {
        (None, None) => None,
        (Some(cert), Some(key)) => Some(CertSource {
            cert_path: cert.to_path_buf(),
            key_path: key.to_path_buf(),
        }),
        (Some(_), None) => bail!("--tls-cert requires --tls-key (or LARAVEL_WASI_TLS_KEY)"),
        (None, Some(_)) => bail!("--tls-key requires --tls-cert (or LARAVEL_WASI_TLS_CERT)"),
    };
    if default_source.is_none() && tenant_certs.is_empty() {
        return Ok(None);
    }
    let mut seen_hosts = HashSet::with_capacity(tenant_certs.len());
    let mut sni_sources = Vec::with_capacity(tenant_certs.len());
    for (host, c, k) in tenant_certs {
        let canonical = host.trim_end_matches('.').to_ascii_lowercase();
        if canonical.is_empty() {
            bail!("tenant TLS hostname must not be empty");
        }
        if DnsName::try_from(canonical.clone()).is_err() {
            bail!(
                "tenant TLS hostname {canonical:?} must be a DNS name (SNI does not carry IP literals; use --tls-cert/--tls-key for IP endpoints)"
            );
        }
        if !seen_hosts.insert(canonical.clone()) {
            bail!("duplicate tenant TLS hostname {canonical:?}");
        }
        sni_sources.push((
            canonical,
            CertSource {
                cert_path: c.clone(),
                key_path: k.clone(),
            },
        ));
    }
    // `ring` is our chosen zero-C/CMake TLS provider; rustls >= 0.23.48 deprecates it in favor of aws-lc-rs.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let resolver = Arc::new(DynamicCertResolver::new(
        Arc::clone(&provider),
        default_source,
        sni_sources,
    )?);
    let cloned = Arc::clone(&resolver);
    let cert_resolver: Arc<dyn ResolvesServerCert> = cloned;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| wasmtime::format_err!("failed to configure TLS versions: {e}"))?
        .with_no_client_auth()
        .with_cert_resolver(cert_resolver);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Some(TlsBundle {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        reloader: resolver,
    }))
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
        generate_ephemeral_cert_for(label, "DNS:localhost,IP:127.0.0.1", "localhost")
    }

    pub(crate) fn generate_ephemeral_cert_for(label: &str, san: &str, cn: &str) -> EphemeralCert {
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
                &format!("/CN={cn}"),
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-addext",
                &format!("subjectAltName={san}"),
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
        let bundle = from_config(Some(&cert.cert_path), Some(&cert.key_path), &[])
            .expect("valid cert/key should load")
            .expect("bundle should be Some");
        assert_eq!(
            bundle.acceptor.config().alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
    }

    #[test]
    fn rejects_half_configured_or_mismatched_tls_paths() {
        let cert_a = generate_ephemeral_cert("a");
        let cert_b = generate_ephemeral_cert("b");
        assert!(from_config(None, None, &[]).unwrap().is_none());
        assert!(from_config(Some(&cert_a.cert_path), None, &[]).is_err());
        assert!(from_config(None, Some(&cert_a.key_path), &[]).is_err());
        assert!(from_config(Some(&cert_a.cert_path), Some(&cert_b.key_path), &[]).is_err());
    }

    #[test]
    fn sni_selects_per_tenant_cert_validates_san_and_hot_reloads() {
        let default_cert = generate_ephemeral_cert("default");
        let tenant_a = generate_ephemeral_cert_for("a", "DNS:a.example.test", "a.example.test");
        let tenant_a_v2 =
            generate_ephemeral_cert_for("a-v2", "DNS:a.example.test", "a.example.test");

        // Mismatched SAN for tenant hostname must be rejected at load time.
        assert!(
            from_config(
                None,
                None,
                &[(
                    "wrong.example.test".into(),
                    tenant_a.cert_path.clone(),
                    tenant_a.key_path.clone(),
                )],
            )
            .is_err()
        );

        let bundle = from_config(
            Some(&default_cert.cert_path),
            Some(&default_cert.key_path),
            &[(
                "a.example.test".into(),
                tenant_a.cert_path.clone(),
                tenant_a.key_path.clone(),
            )],
        )
        .expect("sni bundle loads")
        .expect("bundle present");

        let ck_default = bundle.reloader.resolve_for_host(None).unwrap();
        let ck_a_v1 = bundle
            .reloader
            .resolve_for_host(Some("A.EXAMPLE.TEST."))
            .unwrap();
        assert_ne!(ck_default.cert[0].as_ref(), ck_a_v1.cert[0].as_ref());
        assert!(bundle.reloader.reload_if_changed().is_none());

        // Rotate tenant A's cert/key on disk and verify atomic hot-reload swaps it in.
        std::fs::copy(&tenant_a_v2.cert_path, &tenant_a.cert_path).unwrap();
        std::fs::copy(&tenant_a_v2.key_path, &tenant_a.key_path).unwrap();
        assert!(
            bundle
                .reloader
                .reload_if_changed()
                .expect("change detected")
                .is_ok()
        );
        let ck_a_v2 = bundle
            .reloader
            .resolve_for_host(Some("a.example.test"))
            .unwrap();
        assert_ne!(ck_a_v1.cert[0].as_ref(), ck_a_v2.cert[0].as_ref());

        // Building a QUIC ServerConfig succeeds on the same DynamicCertResolver.
        assert!(
            bundle
                .build_quic_server_config(2, Duration::from_secs(60))
                .is_ok()
        );
    }
}
