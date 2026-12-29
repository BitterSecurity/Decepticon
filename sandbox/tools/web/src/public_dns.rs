use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use serde::Deserialize;
use wreq::redirect::Policy as RedirectPolicy;

use crate::safety::ip_blocked;

const DOH_ENDPOINT: &str = "https://cloudflare-dns.com/dns-query";

#[derive(Clone)]
pub(crate) struct DohClient {
    client: wreq::Client,
    endpoint: url::Url,
}

#[derive(Deserialize)]
struct DohResponse {
    #[serde(rename = "Status")]
    status: Option<u16>,
    #[serde(rename = "TC")]
    truncated: Option<bool>,
    #[serde(rename = "Answer")]
    answers: Option<Vec<DohAnswer>>,
}

#[derive(Deserialize)]
struct DohAnswer {
    #[serde(rename = "type")]
    record_type: Option<u16>,
    data: Option<String>,
}

impl DohClient {
    pub(crate) fn new() -> Result<Self, String> {
        let client = wreq::Client::builder()
            .no_proxy()
            .redirect(RedirectPolicy::none())
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            endpoint: url::Url::parse(DOH_ENDPOINT).expect("fixed DoH endpoint"),
        })
    }

    pub(crate) async fn resolve(&self, host: &str) -> Result<SocketAddr, String> {
        let mut endpoint = self.endpoint.clone();
        endpoint
            .query_pairs_mut()
            .append_pair("name", host)
            .append_pair("type", "A");
        let response = self
            .client
            .get(endpoint.as_str())
            .header("Accept", "application/dns-json")
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status() != wreq::StatusCode::OK {
            return Err("public DNS resolver returned an error".to_owned());
        }
        let body = response.bytes().await.map_err(|error| error.to_string())?;
        parse_doh_answer(&body).map(|ip| SocketAddr::new(ip.into(), 0))
    }
}

fn parse_doh_answer(body: &[u8]) -> Result<Ipv4Addr, String> {
    let payload: DohResponse = serde_json::from_slice(body)
        .map_err(|_| "public DNS resolver returned invalid JSON".to_owned())?;
    if payload.status != Some(0) || payload.truncated == Some(true) {
        return Err("public DNS resolver returned an invalid response".to_owned());
    }
    let answers = payload
        .answers
        .ok_or_else(|| "public DNS resolver returned no answers".to_owned())?;
    let mut selected = None;
    for answer in answers {
        if answer.record_type != Some(1) {
            continue;
        }
        let ip = answer
            .data
            .as_deref()
            .ok_or_else(|| "public DNS resolver returned invalid IPv4".to_owned())?
            .parse::<Ipv4Addr>()
            .map_err(|_| "public DNS resolver returned invalid IPv4".to_owned())?;
        if ip_blocked(ip.into()) {
            return Err("resolved address is private or reserved".to_owned());
        }
        selected.get_or_insert(ip);
    }
    selected.ok_or_else(|| "public DNS resolver returned no IPv4 addresses".to_owned())
}

pub(crate) fn select_public_system_address(
    addresses: impl IntoIterator<Item = SocketAddr>,
) -> Result<SocketAddr, String> {
    let mut selected = None;
    for address in addresses {
        if ip_blocked(address.ip()) {
            return Err("resolved address is private or reserved".to_owned());
        }
        if address.is_ipv4() {
            selected.get_or_insert(SocketAddr::new(address.ip(), 0));
        }
    }
    selected.ok_or_else(|| "public DNS resolver returned no IPv4 addresses".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{DohClient, parse_doh_answer, select_public_system_address};
    use std::net::{Ipv4Addr, SocketAddr};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn validates_every_doh_a_answer_before_selecting_one() {
        let public = br#"{"Status":0,"Answer":[{"type":5,"data":"alias.example"},{"type":1,"data":"8.8.8.8"},{"type":1,"data":"1.1.1.1"}]}"#;
        assert_eq!(parse_doh_answer(public), Ok(Ipv4Addr::new(8, 8, 8, 8)));
        let private_after_public =
            br#"{"Status":0,"Answer":[{"type":1,"data":"8.8.8.8"},{"type":1,"data":"127.0.0.1"}]}"#;
        assert_eq!(
            parse_doh_answer(private_after_public).unwrap_err(),
            "resolved address is private or reserved"
        );
    }

    #[test]
    fn incomplete_or_malformed_doh_answers_fail_closed() {
        for payload in [
            br#"{"Status":2}"#.as_slice(),
            br#"{"Status":0}"#,
            br#"{"Status":0,"TC":true,"Answer":[{"type":1,"data":"8.8.8.8"}]}"#,
            br#"{"Status":0,"Answer":[]}"#,
            br#"{"Status":0,"Answer":[{"type":1,"data":"bad"}]}"#,
            br#"{"Status":0,"Answer":[{"type":1}]}"#,
            br#"not json"#,
        ] {
            assert!(parse_doh_answer(payload).is_err(), "{payload:?}");
        }
    }

    #[test]
    fn system_answers_reject_private_and_ipv6_only_results() {
        let public: SocketAddr = "8.8.8.8:0".parse().unwrap();
        let private: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let public_v6: SocketAddr = "[2606:4700:4700::1111]:0".parse().unwrap();
        assert_eq!(select_public_system_address([public]), Ok(public));
        assert!(select_public_system_address([public, private]).is_err());
        assert!(select_public_system_address([public_v6]).is_err());
    }

    #[tokio::test]
    async fn doh_client_returns_the_validated_address() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/dns-query", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0u8; 1024];
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0, "DoH request ended before headers");
                request.extend_from_slice(&chunk[..count]);
                if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    break;
                }
            }
            let body = br#"{"Status":0,"Answer":[{"type":5,"data":"alias.example"},{"type":1,"data":"8.8.8.8"}]}"#;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let mut client = DohClient::new().unwrap();
        client.endpoint = url::Url::parse(&endpoint).unwrap();
        assert_eq!(
            client.resolve("xn--bcher-kva.invalid").await,
            Ok("8.8.8.8:0".parse().unwrap())
        );
        let request = server.await.unwrap();
        assert!(request.starts_with("GET /dns-query?name=xn--bcher-kva.invalid&type=A HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("accept: application/dns-json")
        );
    }
}
