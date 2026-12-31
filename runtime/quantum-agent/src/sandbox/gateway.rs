//! How this process reaches the OpenShell gateway.

use std::path::Path;

use openshell_sdk::{ClientConfig, ClientIdentity};

/// Directory holding `ca.crt`, `tls.crt` and `tls.key`, the layout of the
/// OpenShell CLI's `mtls` directory.
pub const TLS_DIR_ENV: &str = "DECEPTICON_OPENSHELL_TLS_DIR";

/// SDK configuration for `endpoint`, a URL or a bare `host:port`. A bare
/// `host:port` means https, and https requires [`TLS_DIR_ENV`].
pub fn client_config(endpoint: &str) -> Result<ClientConfig, String> {
    let tls_dir = std::env::var_os(TLS_DIR_ENV);
    client_config_with(endpoint, tls_dir.as_deref().map(Path::new))
}

fn client_config_with(endpoint: &str, tls_dir: Option<&Path>) -> Result<ClientConfig, String> {
    let gateway = if endpoint.contains("://") {
        endpoint.to_owned()
    } else {
        format!("https://{endpoint}")
    };
    let https = gateway.starts_with("https://");
    let mut config = ClientConfig::new(gateway);
    if !https {
        return Ok(config);
    }
    let dir = tls_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            format!("OpenShell gateway connection failed: https requires {TLS_DIR_ENV}")
        })?;
    let read = |name: &str| {
        let path = dir.join(name);
        std::fs::read(&path).map_err(|error| {
            format!(
                "OpenShell gateway connection failed: cannot read {}: {error}",
                path.display()
            )
        })
    };
    config.ca_cert = Some(read("ca.crt")?);
    config.client_identity = Some(ClientIdentity::new(read("tls.crt")?, read("tls.key")?));
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in files {
            std::fs::write(dir.path().join(name), name.as_bytes()).unwrap();
        }
        dir
    }

    #[test]
    fn bare_endpoint_is_https_with_the_bundle_identity() {
        let dir = bundle(&["ca.crt", "tls.crt", "tls.key"]);
        let config = client_config_with("openshell-gateway:8080", Some(dir.path())).unwrap();
        assert_eq!(config.gateway, "https://openshell-gateway:8080");
        assert_eq!(config.ca_cert.as_deref(), Some(b"ca.crt".as_slice()));
        assert!(config.client_identity.is_some());
    }

    #[test]
    fn https_without_a_tls_directory_is_refused() {
        for dir in [None, Some(Path::new(""))] {
            let error = client_config_with("https://gateway:8080", dir)
                .err()
                .expect("https without a bundle");
            assert!(error.contains(TLS_DIR_ENV), "{error}");
        }
    }

    #[test]
    fn https_with_an_incomplete_bundle_names_the_missing_file() {
        let dir = bundle(&["ca.crt", "tls.crt"]);
        let error = client_config_with("gateway:8080", Some(dir.path()))
            .err()
            .expect("incomplete bundle");
        assert!(error.contains("tls.key"), "{error}");
    }

    #[test]
    fn explicit_plaintext_endpoint_carries_no_identity() {
        let config = client_config_with("http://127.0.0.1:8080", None).unwrap();
        assert!(config.ca_cert.is_none() && config.client_identity.is_none());
    }
}
