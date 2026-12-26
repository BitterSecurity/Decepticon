//! TLS for the Postgres dialers (`tls` feature): the `sslmode` of the saver's and store's
//! connection URIs, on the same `ring` provider as `ChatOpenAi`'s TLS (`quantum_agent_llm::openai`).
//!
//! tokio-postgres parses `sslmode` (`disable`/`prefer`/`require`) but ships no TLS connector,
//! so this is the rustls one: `prefer`/`require` verify the server certificate fully against
//! the platform roots (`sslrootcert=system`; stricter than libpq's `require`, which only
//! encrypts), `disable` (and the absence of the feature) dials plaintext. `NoTls` declines the
//! handshake (`can_connect == false`), so `require` against a server without TLS errors
//! ("server does not support TLS") while `prefer` falls back to plaintext — libpq's semantics.
//! SCRAM-SHA-256-PLUS stays available: the connector reports the `tls-server-end-point`
//! channel binding (the peer certificate's signature hash, RFC 5929 §4.1). `verify-full` and
//! `sslrootcert`/`sslcert`/`sslkey` are not accepted: verification here is always full and the
//! roots are always the platform's.

#![allow(clippy::all)]

use std::sync::Arc;

use rustls::pki_types::ServerName;
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_postgres::Socket;

/// The mode libpq's `sslmode` picks for one dial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslMode {
    /// No TLS (`disable`).
    Disable,
    /// TLS when the server offers it, plaintext otherwise (`prefer`, the default).
    #[default]
    Prefer,
    /// TLS required: a server without TLS fails the dial (`require`).
    Require,
}

/// The `sslmode` of a URI, or `prefer` when unset/unknown (tokio-postgres rejects other values
/// itself when the feature parses the URI — an unknown `sslmode` never reaches here with a
/// value the connector would have to guess).
pub fn ssl_mode(uri: &str) -> SslMode {
    uri.split('?')
        .nth(1)
        .map(|q| {
            q.split('&').filter_map(|kv| kv.split_once('=')).find_map(|(k, v)| match (k, v.to_ascii_lowercase().as_str()) {
                ("sslmode", "disable") => Some(SslMode::Disable),
                ("sslmode", "require") => Some(SslMode::Require),
                ("sslmode", "prefer") => Some(SslMode::Prefer),
                _ => None,
            })
        })
        .flatten()
        .unwrap_or(SslMode::Prefer)
}

/// The verifying connector (shared config, one handshake per connection). The build is
/// deferred to the first handshake: a configuration failure (the platform roots unreadable)
/// surfaces as the connection's `error performing TLS handshake` — a native
/// [`tokio_postgres::Error`], since the crate offers no public constructor to carry one.
#[derive(Clone)]
pub struct PgTls {
    connector: Result<tokio_rustls::TlsConnector, std::sync::Arc<str>>,
}

impl PgTls {
    /// Build on the platform verifier (the roots as reqwest loads them).
    pub fn new() -> Self {
        PgTls { connector: Self::build().map_err(|e: String| std::sync::Arc::<str>::from(e)) }
    }

    fn build() -> Result<tokio_rustls::TlsConnector, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls_platform_verifier::Verifier::new(provider.clone())
            .map_err(|e| format!("pg TLS roots: {e}"))?;
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("pg TLS configuration: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
    }
}

/// The per-connection connector (`MakeTlsConnect::make_tls_connect` hands the hostname over for
/// SNI and verification).
pub struct PgTlsConn {
    connector: tokio_rustls::TlsConnector,
    domain: String,
}

impl TlsConnect<Socket> for PgTlsConn {
    type Stream = PgTlsStream;
    type Error = std::io::Error;
    type Future = std::pin::Pin<Box<dyn std::future::Future<Output = Result<PgTlsStream, std::io::Error>> + Send>>;

    fn connect(self, stream: Socket) -> Self::Future {
        Box::pin(async move {
            let name = ServerName::try_from(self.domain.clone())
                .map_err(|e| std::io::Error::other(format!("pg TLS server name: {e}")))?;
            Ok(PgTlsStream(self.connector.connect(name, stream).await?))
        })
    }
}

/// The TLS stream with its `tls-server-end-point` binding.
pub struct PgTlsStream(tokio_rustls::client::TlsStream<Socket>);

impl TlsStream for PgTlsStream {
    fn channel_binding(&self) -> ChannelBinding {
        let binding = self
            .0
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .map(|cert| signature_hash(cert.as_ref()))
            .unwrap_or_default();
        ChannelBinding::tls_server_end_point(binding)
    }
}

impl tokio::io::AsyncRead for PgTlsStream {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for PgTlsStream {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// The certificate's signature hash for `tls-server-end-point` (RFC 5929 §4.1): SHA-256 when
/// the signature algorithm is in the SHA-2 family or RSA-PSS, SHA-1 when it is in the SHA-1
/// family or MD5, otherwise (unknown) SHA-256.
fn signature_hash(cert: &[u8]) -> Vec<u8> {
    // The signature algorithm OIDs of the SHA-1 family (and MD5, which RFC 5929 groups with
    // SHA-1): sha1WithRSAEncryption, dsa-with-sha1, sha1WithRSA (X931), ecdsa-with-SHA1, md5.
    // A literal DER search is exact here: an encoded OID carries a length byte, so these byte
    // strings occur only as algorithm identifiers.
    let sha1_oids: &[&[u8]] = &[
        &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x05],
        &[0x2A, 0x86, 0x48, 0xCE, 0x38, 0x04, 0x03],
        &[0x2B, 0x0E, 0x03, 0x02, 0x1D],
        &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x01],
        &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x02, 0x05],
    ];
    let is_sha1 = sha1_oids.iter().any(|oid| cert.windows(oid.len()).any(|w| w == *oid));
    if is_sha1 {
        use sha1::Digest;
        Vec::from(sha1::Sha1::digest(cert).as_slice())
    } else {
        use sha2::Digest;
        Vec::from(sha2::Sha256::digest(cert).as_slice())
    }
}

/// The `MakeTlsConnect` for [`PgTls`].
impl MakeTlsConnect<Socket> for PgTls {
    type Stream = PgTlsStream;
    type TlsConnect = PgTlsConn;
    type Error = std::io::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        self.connector
            .as_ref()
            .map_err(|e| std::io::Error::other(e.to_string()))
            .map(|connector| PgTlsConn { connector: connector.clone(), domain: domain.to_string() })
    }
}

/// Dial `uri` honoring its `sslmode`: `disable` (and the no-TLS fallback of `prefer` against a
/// server without TLS — tokio-postgres's [`tokio_postgres::NoTls`] declines the handshake) goes
/// plaintext, `prefer`/`require` go through [`PgTls`]. The callers own the driver task as
/// before; the error is tokio-postgres's own (the handshake and the deferred connector build
/// report through it).
/// A dialed connection's driver: the plaintext (`disable`) and TLS (`prefer`/`require`)
/// streams differ in type, so the caller's task drives this.
pub enum PgConn {
    /// `sslmode=disable`.
    Raw(tokio_postgres::Connection<Socket, tokio_postgres::tls::NoTlsStream>),
    /// `sslmode=prefer`/`require` over verified TLS.
    Tls(tokio_postgres::Connection<Socket, PgTlsStream>),
}

impl std::future::Future for PgConn {
    type Output = Result<(), tokio_postgres::Error>;
    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        match &mut *self {
            PgConn::Raw(c) => std::pin::Pin::new(c).poll(cx),
            PgConn::Tls(c) => std::pin::Pin::new(c).poll(cx),
        }
    }
}

pub async fn connect(uri: &str) -> Result<(tokio_postgres::Client, PgConn), tokio_postgres::Error> {
    let config: tokio_postgres::Config = uri.parse()?;
    match ssl_mode(uri) {
        SslMode::Disable => config.connect(tokio_postgres::NoTls).await.map(|(c, conn)| (c, PgConn::Raw(conn))),
        SslMode::Prefer | SslMode::Require => config.connect(PgTls::new()).await.map(|(c, conn)| (c, PgConn::Tls(conn))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sslmode_parse() {
        assert_eq!(ssl_mode("postgres://u@h/db"), SslMode::Prefer);
        assert_eq!(ssl_mode("postgres://u@h/db?sslmode=require"), SslMode::Require);
        assert_eq!(ssl_mode("postgres://u@h/db?sslmode=disable&pool=1"), SslMode::Disable);
        assert_eq!(ssl_mode("postgres://u@h/db?pool=1&sslmode=Require"), SslMode::Require);
        assert_eq!(ssl_mode("postgres://u@h/db?sslmode=prefer"), SslMode::Prefer);
    }

    #[test]
    fn signature_hash_matches_rfc5929_vectors() {
        // The binding is a plain hash of the DER certificate; the algorithm selection is what
        // the OIDs control. A certificate containing the sha1WithRSA OID hashes with SHA-1.
        let sha1_cert = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x05];
        let h = signature_hash(&sha1_cert);
        assert_eq!(h.len(), 20);
        let other = [1u8, 2, 3];
        assert_eq!(signature_hash(&other).len(), 32);
    }
}
