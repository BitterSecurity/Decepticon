//! TLS for the server's own persistence connections (`tls` feature): the records pool's
//! Postgres `sslmode` (the verifying connector is the Postgres backend crate's
//! [`quantum_agent_checkpoint_postgres::tls`], shared with the saver and the store) and Redis's
//! `rediss://`.
//!
//! Upstream runs its persistence over TLS-terminating infrastructure and documents the
//! contract ("Use `sslmode=require` or a stricter verification mode for PostgreSQL" /
//! "`rediss://` for Redis", "If Redis TLS uses a private certificate authority, set
//! `REDIS_TLS_CA_CERT` to the base64-encoded PEM CA bundle" — docs.langchain.com
//! langsmith/configure-iam-auth, self-host-external-postgres, env-var-self-hosted).
//!
//! The Redis side is the crate's own TLS machinery (`redis` feature `tokio-rustls-comp`,
//! which brings `tls-rustls`): `rediss://` URLs connect through
//! [`redis::Client::build_with_tls`], and `REDIS_TLS_CA_CERT` (the base64-encoded PEM CA
//! bundle) replaces the system roots for a private CA. A `rediss` URL without the feature
//! fails loudly (`Cannot connect to TCP with TLS without the tls feature`).

use quantum_agent_checkpoint_postgres::tls::{PgTls, SslMode, ssl_mode};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

use crate::pg::PgConn;

/// One records-pool connection with the URI's `sslmode`: `disable` dials plaintext,
/// `prefer`/`require` go through [`PgTls`].
pub async fn connect_tls_one(uri: &str) -> Result<(tokio_postgres::Client, PgConn), String> {
    let config: tokio_postgres::Config = uri.parse().map_err(|e| format!("database uri: {e}"))?;
    match ssl_mode(uri) {
        SslMode::Disable => {
            let (c, conn) = config
                .connect(tokio_postgres::NoTls)
                .await
                .map_err(|e| format!("connect: {e}"))?;
            Ok((c, PgConn::Raw(conn)))
        }
        SslMode::Prefer | SslMode::Require => {
            let (c, conn) = config
                .connect(PgTls::new())
                .await
                .map_err(|e| format!("connect: {e}"))?;
            Ok((c, PgConn::Tls(conn)))
        }
    }
}

/// The PEM CA bundle for `REDIS_TLS_CA_CERT` (base64-encoded PEM, upstream's contract): decoded
/// once, parsed to DER trust anchors for the Redis client's TLS config.
pub fn redis_ca() -> Result<Option<Vec<u8>>, String> {
    let Some(v) = std::env::var("REDIS_TLS_CA_CERT")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        return Ok(None);
    };
    redis_ca_bundle(&v)
}

/// The decoded, validated bundle behind [`redis_ca`] (the pure part, testable without touching
/// the process environment).
fn redis_ca_bundle(b64: &str) -> Result<Option<Vec<u8>>, String> {
    let pem = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(b64.trim().as_bytes())
            .map_err(|e| format!("REDIS_TLS_CA_CERT is not base64: {e}"))?
    };
    // Validate eagerly (the crate parses lazily at connect time; a bad bundle should fail the
    // startup with a clear message instead of a connect error).
    let parsed = CertificateDer::pem_slice_iter(&pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("REDIS_TLS_CA_CERT: {e}"))?;
    if parsed.is_empty() {
        return Err("REDIS_TLS_CA_CERT: no certificates in the bundle".into());
    }
    Ok(Some(pem))
}

/// The Redis client for `uri`, TLS-wrapped (`rediss://`) with the `REDIS_TLS_CA_CERT` bundle
/// when set (the private CA replaces the system roots, as the crate does). A `redis://` URL
/// passes through unchanged — except when a bundle is also set, which is a configuration
/// error (the crate builds TLS clients only for `rediss://`).
pub fn redis_client(uri: &str) -> Result<redis::Client, String> {
    let client = redis::Client::open(uri).map_err(|e| format!("redis uri: {e}"))?;
    let Some(pem) = redis_ca()? else {
        return Ok(client);
    };
    if !uri.starts_with("rediss://") {
        return Err("REDIS_TLS_CA_CERT set but the Redis URI is not rediss://".into());
    }
    redis::Client::build_with_tls(
        uri,
        redis::TlsCertificates {
            client_tls: None,
            root_cert: Some(pem),
        },
    )
    .map_err(|e| format!("redis TLS: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_ca_rejects_garbage() {
        // Not base64 / not a PEM bundle.
        assert!(redis_ca_bundle("bm90IGEgY2VydAo=").is_err());
        assert!(redis_ca_bundle("!!!not base64!!!").is_err());
        // An empty value means "no bundle" (the env filter), a whitespace one is an error.
        assert!(redis_ca_bundle("").is_err());
    }
}
