//! Connections for `httpx`: TCP, environment proxies, and TLS.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

use super::proxy::{Proxies, Proxy};
use super::wire::{Exchange, Stream, Wire, errno_text, timeout_text};
use super::{Flavor, Header, Options, Request, Url, find};
use crate::python_tool::python_error;

/// anyio waits this long for one address before it also tries the next.
const NEXT_ADDRESS_DELAY: Duration = Duration::from_millis(250);

fn connect_error(message: impl Into<String>) -> Fail {
    python_error("ConnectError", message)
}

/// Connect as httpx would for `request` and read the head of the response.
pub(super) async fn open(
    options: &Options,
    proxies: &Proxies,
    request: &Request,
) -> Result<Exchange, Fail> {
    let url = &request.url;
    if url.is_relative() {
        return Err(python_error(
            "UnsupportedProtocol",
            "Request URL is missing an 'http://' or 'https://' protocol.",
        ));
    }
    if !matches!(url.scheme.as_str(), "http" | "https" | "ws" | "wss") {
        return Err(python_error(
            "UnsupportedProtocol",
            format!(
                "Request URL has an unsupported protocol '{}://'.",
                url.scheme
            ),
        ));
    }
    let mut headers = request.headers.clone();
    let mut target = url.target();
    let stream = match proxies.find(url) {
        Some(proxy) if url.scheme == "http" => {
            headers = merge_headers(&proxy.headers, headers);
            target = absolute_target(url);
            connect(options, &proxy.url, true).await?
        }
        Some(proxy) => tunnel(options, proxy, url).await?,
        None => connect(options, url, options.verify).await?,
    };
    Wire::new(stream, options.timeout, options.flavor)
        .exchange(&request.method, &target, headers, &request.body)
        .await
}

fn merge_headers(defaults: &[Header], headers: Vec<Header>) -> Vec<Header> {
    let missing = |header: &&Header| {
        let name = String::from_utf8_lossy(&header.0);
        find(&headers, &name).is_none()
    };
    let mut merged: Vec<Header> = defaults.iter().filter(missing).cloned().collect();
    merged.extend(headers);
    merged
}

fn absolute_target(url: &Url) -> String {
    let port = url.port.map(|port| format!(":{port}")).unwrap_or_default();
    format!("{}://{}{port}{}", url.scheme, url.host, url.target())
}

async fn tunnel(options: &Options, proxy: &Proxy, url: &Url) -> Result<Box<dyn Stream>, Fail> {
    let target = format!("{}:{}", url.host, url.connect_port());
    let defaults = [
        (b"Host".to_vec(), target.clone().into_bytes()),
        (b"Accept".to_vec(), b"*/*".to_vec()),
    ];
    let headers = merge_headers(&defaults, proxy.headers.clone());
    let stream = connect(options, &proxy.url, true).await?;
    let exchange = Wire::new(stream, options.timeout, options.flavor)
        .exchange("CONNECT", &target, headers, b"")
        .await?;
    if !(200..300).contains(&exchange.head.status) {
        let reason: String = exchange
            .head
            .reason
            .iter()
            .filter(|byte| byte.is_ascii())
            .map(|byte| char::from(*byte))
            .collect();
        let message = format!("{} {reason}", exchange.head.status);
        return Err(python_error("ProxyError", message));
    }
    let stream = exchange.into_wire().into_stream();
    let handshake = start_tls(stream, &url.host, options.verify);
    in_time(options, handshake).await
}

async fn in_time<T>(
    options: &Options,
    work: impl Future<Output = Result<T, Fail>>,
) -> Result<T, Fail> {
    match tokio::time::timeout(options.connect_timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(python_error("ConnectTimeout", timeout_text(options.flavor))),
    }
}

async fn connect(options: &Options, url: &Url, verify: bool) -> Result<Box<dyn Stream>, Fail> {
    let port = u16::try_from(url.connect_port())
        .map_err(|_| python_error("OverflowError", "connect(): port must be 0-65535."))?;
    let stream = in_time(options, connect_tcp(&url.host, port, options.flavor)).await?;
    if matches!(url.scheme.as_str(), "https" | "wss") {
        in_time(options, start_tls(Box::new(stream), &url.host, verify)).await
    } else {
        Ok(Box::new(stream))
    }
}

/// The libc number that Python puts in front of a resolver error.
pub(super) fn resolver_error(error: &std::io::Error) -> Fail {
    let text = error.to_string();
    let reason = text.rsplit(": ").next().unwrap_or(&text);
    let number = match reason {
        "Name or service not known" => -2,
        "Temporary failure in name resolution" => -3,
        "Non-recoverable failure in name resolution" => -4,
        "No address associated with hostname" => -5,
        _ => return connect_error(reason),
    };
    connect_error(format!("[Errno {number}] {reason}"))
}

async fn connect_tcp(host: &str, port: u16, flavor: Flavor) -> Result<TcpStream, Fail> {
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| resolver_error(&error))?
        .collect();
    let connected = match flavor {
        Flavor::Async => race(addresses).await,
        Flavor::Sync => TcpStream::connect(addresses.as_slice()).await,
    };
    let stream = connected.map_err(|error| match (flavor, error.raw_os_error()) {
        (Flavor::Sync, Some(_)) => connect_error(errno_text(&error)),
        _ => connect_error("All connection attempts failed"),
    })?;
    stream
        .set_nodelay(true)
        .map_err(|error| connect_error(error.to_string()))?;
    Ok(stream)
}

async fn race(addresses: Vec<SocketAddr>) -> std::io::Result<TcpStream> {
    if addresses.is_empty() {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    let attempts = (0u32..).zip(addresses).map(|(index, address)| {
        Box::pin(async move {
            tokio::time::sleep(NEXT_ADDRESS_DELAY * index).await;
            TcpStream::connect(address).await
        })
    });
    futures::future::select_ok(attempts)
        .await
        .map(|(stream, _)| stream)
}

async fn start_tls(
    stream: Box<dyn Stream>,
    host: &str,
    verify: bool,
) -> Result<Box<dyn Stream>, Fail> {
    let name =
        ServerName::try_from(host.to_owned()).map_err(|error| connect_error(error.to_string()))?;
    let stream = TlsConnector::from(Arc::new(tls_config(verify)?))
        .connect(name, stream)
        .await
        .map_err(|error| connect_error(error.to_string()))?;
    Ok(Box::new(stream))
}

fn tls_config(verify: bool) -> Result<ClientConfig, Fail> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| connect_error(error.to_string()))?;
    let mut config = if verify {
        let verifier = rustls_platform_verifier::Verifier::new(provider)
            .map_err(|error| connect_error(error.to_string()))?;
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
            .with_no_client_auth()
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// httpx `verify=False`, which `http_request` uses for lab targets with
/// self-signed certificates unless `DECEPTICON_HTTP_VERIFY_TLS` is set.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
