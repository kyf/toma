//! An endpoint belongs to one provider instance, never to a model turn.
use reqwest::{Client, Request, RequestBuilder, Url};
use std::net::Ipv4Addr;
use toma_core::{Error, Result};

pub struct Endpoint {
    base: Url,
    client: Client,
}

fn invalid() -> Error {
    // A malformed URL can contain secrets. Do not include the URL or parser error.
    Error::Config("invalid provider base URL".into())
}

impl Endpoint {
    /// HTTPS for remote hosts. Plain HTTP is restricted to local loopback services.
    pub fn new(base: &str) -> Result<Self> {
        // Check before URL parsing, which may silently strip whitespace, credentials
        // with an empty user name, and traversal segments from a gateway prefix.
        let (_, rest) = base.split_once("://").ok_or_else(invalid)?;
        let authority = rest.split('/').next().ok_or_else(invalid)?;
        if authority.is_empty()
            || authority.contains('@')
            || authority.ends_with(':')
            || base.contains(['\\', '?', '#'])
            || base.chars().any(|c| c.is_whitespace() || c.is_control())
            || rest.split('/').any(|s| {
                let part = s.to_ascii_lowercase().replace("%2e", ".");
                matches!(part.as_str(), "." | "..") || part.contains("%2f") || part.contains("%5c")
            })
        {
            return Err(invalid());
        }
        let base = Url::parse(base.trim_end_matches('/')).map_err(|_| invalid())?;
        let host = base.host_str().ok_or_else(invalid)?;
        let loopback = matches!(host, "localhost" | "[::1]")
            || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback());
        let client = match base.scheme() {
            "https" => super::client(false)?,
            "http" if loopback => super::client(true)?,
            _ => return Err(invalid()),
        };
        Ok(Self { base, client })
    }

    /// Append protocol-owned path segments without replacing the gateway prefix.
    pub fn post(&self, segments: &[&str]) -> Result<RequestBuilder> {
        self.request(reqwest::Method::POST, segments)
    }

    pub fn request(&self, method: reqwest::Method, segments: &[&str]) -> Result<RequestBuilder> {
        if segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
            return Err(invalid());
        }
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| invalid())?
            .pop_if_empty()
            .extend(segments);
        Ok(self.client.request(method, url))
    }

    pub async fn send(&self, request: Request) -> Result<serde_json::Value> {
        super::send(&self.client, request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_prefix_and_encodes_route_segments() -> Result<()> {
        for base in [
            "https://ark.cn-beijing.volces.com/api/v3",
            "https://gateway.example:8443/tenant/one/v1",
            "http://localhost:9100",
            "http://127.0.0.1:11434",
            "http://[::1]:11434/edge",
        ] {
            for slash in ["", "/", "///"] {
                let endpoint = Endpoint::new(&format!("{base}{slash}"))?;
                let request = endpoint.post(&["chat", "completions"])?.build().unwrap();
                assert_eq!(request.url().as_str(), format!("{base}/chat/completions"));
                let request = endpoint.post(&["responses"])?.build().unwrap();
                assert_eq!(request.url().as_str(), format!("{base}/responses"));
            }
        }
        let endpoint = Endpoint::new("https://gateway.example/v1")?;
        let req = endpoint.post(&["//elsewhere/?key"])?.build().unwrap();
        assert_eq!(
            req.url().as_str(),
            "https://gateway.example/v1/%2F%2Felsewhere%2F%3Fkey"
        );
        Ok(())
    }

    #[test]
    fn rejects_unsafe_or_ambiguous_destinations_without_echoing_input() {
        for base in [
            "",
            "/v1",
            "https:///v1",
            "https://",
            "ftp://host",
            "http://remote.example",
            "http://localhost.example",
            "http://192.168.1.1",
            "http://[::]",
            "https://@host",
            "https://private:secret@host",
            "https://host?key=secret",
            "https://host/#secret",
            "https://host:70000",
            " https://host",
            "https://host/a\nb",
            "https://host\\other",
            "https://host/a/../v1",
            "https://host/a/%2E./v1",
            "https://host/a%2fb",
        ] {
            assert!(matches!(Endpoint::new(base), Err(e) if e == invalid()));
        }
    }
}
