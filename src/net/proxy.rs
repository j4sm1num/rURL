// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! HTTP proxy support: environment variables, `NO_PROXY` matching and the
//! `CONNECT` tunnel used for https targets.

use std::net::IpAddr;

use base64::Engine as _;
use http::HeaderValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

use crate::error::{Error, Result};

/// Upper bound for the proxy's response to `CONNECT`.
const MAX_CONNECT_RESPONSE: usize = 16 * 1024;

#[derive(Debug, Clone)]
pub struct Proxy {
    pub url: Url,
    pub host: String,
    pub port: u16,
    /// `Proxy-Authorization` built from the proxy URL's userinfo.
    pub auth: Option<HeaderValue>,
}

impl Proxy {
    pub fn parse(raw: &str) -> Result<Self> {
        let with_scheme = if raw.contains("://") {
            raw.to_owned()
        } else {
            format!("http://{raw}")
        };
        let url =
            Url::parse(&with_scheme).map_err(|e| Error::usage(format!("invalid proxy URL '{raw}': {e}")))?;
        if url.scheme() != "http" {
            return Err(Error::usage(format!(
                "unsupported proxy scheme '{}' (only http:// proxies are supported)",
                url.scheme()
            )));
        }
        let host = url
            .host_str()
            .ok_or_else(|| Error::usage(format!("proxy URL '{raw}' has no host")))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = url.port_or_known_default().unwrap_or(80);
        let auth = if url.username().is_empty() {
            None
        } else {
            let user = percent_encoding::percent_decode_str(url.username()).decode_utf8_lossy();
            let pass = url
                .password()
                .map(|p| {
                    percent_encoding::percent_decode_str(p)
                        .decode_utf8_lossy()
                        .into_owned()
                })
                .unwrap_or_default();
            let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            let mut hv = HeaderValue::from_str(&format!("Basic {token}"))
                .map_err(|_| Error::usage("invalid proxy credentials"))?;
            hv.set_sensitive(true);
            Some(hv)
        };
        Ok(Proxy {
            url,
            host,
            port,
            auth,
        })
    }

    /// Proxy URL without credentials, for display.
    pub fn display(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProxySettings {
    http: Option<Proxy>,
    https: Option<Proxy>,
    no_proxy: NoProxy,
}

impl ProxySettings {
    pub fn none() -> Self {
        Self::default()
    }

    /// An explicit `--proxy` applies to every scheme; `NO_PROXY` still applies.
    pub fn explicit(raw: &str) -> Result<Self> {
        let p = Proxy::parse(raw)?;
        Ok(ProxySettings {
            http: Some(p.clone()),
            https: Some(p),
            no_proxy: NoProxy::from_env(),
        })
    }

    pub fn from_env() -> Result<Self> {
        let get = |names: &[&str]| {
            names
                .iter()
                .find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))
        };
        // httpoxy: in a CGI environment HTTP_PROXY can be set by a client's
        // `Proxy:` request header, so the upper-case form is ignored there.
        let cgi = std::env::var_os("REQUEST_METHOD").is_some();
        let http_names: &[&str] = if cgi {
            &["http_proxy"]
        } else {
            &["http_proxy", "HTTP_PROXY"]
        };
        let all = get(&["all_proxy", "ALL_PROXY"]);
        let http = get(http_names).or_else(|| all.clone());
        let https = get(&["https_proxy", "HTTPS_PROXY"]).or(all);
        Ok(ProxySettings {
            http: http.as_deref().map(Proxy::parse).transpose()?,
            https: https.as_deref().map(Proxy::parse).transpose()?,
            no_proxy: NoProxy::from_env(),
        })
    }

    pub fn for_url(&self, url: &Url) -> Option<&Proxy> {
        let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']');
        let port = url.port_or_known_default()?;
        if self.no_proxy.matches(host, port) {
            return None;
        }
        match url.scheme() {
            "https" => self.https.as_ref(),
            _ => self.http.as_ref(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NoProxy {
    all: bool,
    entries: Vec<NoProxyEntry>,
}

#[derive(Debug, Clone)]
enum NoProxyEntry {
    Domain { name: String, port: Option<u16> },
    Net { addr: IpAddr, prefix: u8 },
}

impl NoProxy {
    pub fn from_env() -> Self {
        std::env::var("no_proxy")
            .or_else(|_| std::env::var("NO_PROXY"))
            .map(|v| Self::parse(&v))
            .unwrap_or_default()
    }

    pub fn parse(s: &str) -> Self {
        let mut np = NoProxy::default();
        for raw in s.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            if raw == "*" {
                np.all = true;
                continue;
            }
            if let Some(net) = parse_net(raw) {
                np.entries.push(net);
                continue;
            }
            let (name, port) = match raw.rsplit_once(':') {
                Some((n, p)) if p.parse::<u16>().is_ok() && !n.contains(':') => (n, p.parse().ok()),
                _ => (raw, None),
            };
            let name = name
                .trim_start_matches("*.")
                .trim_start_matches('.')
                .to_ascii_lowercase();
            if !name.is_empty() {
                np.entries.push(NoProxyEntry::Domain { name, port });
            }
        }
        np
    }

    pub fn matches(&self, host: &str, port: u16) -> bool {
        if self.all {
            return true;
        }
        let host = host.to_ascii_lowercase();
        let ip = host.parse::<IpAddr>().ok();
        self.entries.iter().any(|e| match e {
            NoProxyEntry::Domain { name, port: p } => {
                p.is_none_or(|p| p == port)
                    && (host == *name
                        || host
                            .strip_suffix(name.as_str())
                            .is_some_and(|prefix| prefix.ends_with('.')))
            }
            NoProxyEntry::Net { addr, prefix } => ip.is_some_and(|ip| in_network(ip, *addr, *prefix)),
        })
    }
}

fn parse_net(s: &str) -> Option<NoProxyEntry> {
    let s = s.trim_start_matches('[').trim_end_matches(']');
    let (addr, prefix) = match s.split_once('/') {
        Some((a, p)) => (a.parse::<IpAddr>().ok()?, p.parse::<u8>().ok()?),
        None => {
            let a = s.parse::<IpAddr>().ok()?;
            (a, if a.is_ipv4() { 32 } else { 128 })
        }
    };
    let max = if addr.is_ipv4() { 32 } else { 128 };
    (prefix <= max).then_some(NoProxyEntry::Net { addr, prefix })
}

fn in_network(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(ip), IpAddr::V4(net)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
            u32::from(ip) & mask == u32::from(net) & mask
        }
        (IpAddr::V6(ip), IpAddr::V6(net)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
            u128::from(ip) & mask == u128::from(net) & mask
        }
        _ => false,
    }
}

/// Establish a tunnel through the proxy with `CONNECT host:port`.
pub async fn connect_tunnel(stream: &mut TcpStream, proxy: &Proxy, host: &str, port: u16) -> Result<()> {
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut req = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: {}\r\n",
        crate::request::USER_AGENT
    );
    if let Some(auth) = &proxy.auth {
        let v = auth
            .to_str()
            .map_err(|_| Error::Proxy("invalid proxy credentials".into()))?;
        req.push_str("Proxy-Authorization: ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| Error::Proxy(format!("cannot send CONNECT to {}: {e}", proxy.display())))?;

    // Read the response head byte-chunk-wise until the blank line. A proxy must
    // not send anything after it before we start the TLS handshake.
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| Error::Proxy(format!("reading CONNECT response: {e}")))?;
        if n == 0 {
            return Err(Error::Proxy("proxy closed the connection during CONNECT".into()));
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_CONNECT_RESPONSE {
            return Err(Error::Proxy("CONNECT response headers too large".into()));
        }
    };
    if buf.len() != head_end {
        return Err(Error::Proxy(
            "proxy sent unexpected data after the CONNECT response".into(),
        ));
    }
    let head = String::from_utf8_lossy(buf.get(..head_end).unwrap_or_default());
    let status_line = head.lines().next().unwrap_or_default();
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok());
    match code {
        Some(200..=299) => Ok(()),
        Some(407) => Err(Error::Proxy(format!(
            "proxy {} requires authentication (407); put credentials in the proxy URL",
            proxy.display()
        ))),
        _ => Err(Error::Proxy(format!(
            "proxy {} refused the tunnel: {}",
            proxy.display(),
            status_line.escape_debug()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_proxy_matching() {
        let np = NoProxy::parse("localhost, .internal.corp,example.com:8080, 10.0.0.0/8, ::1");
        assert!(np.matches("localhost", 80));
        assert!(np.matches("a.internal.corp", 443));
        assert!(np.matches("internal.corp", 443));
        assert!(!np.matches("evilinternal.corp", 443));
        assert!(np.matches("example.com", 8080));
        assert!(!np.matches("example.com", 443));
        assert!(np.matches("10.1.2.3", 80));
        assert!(!np.matches("11.0.0.1", 80));
        assert!(np.matches("::1", 80));
        assert!(NoProxy::parse("*").matches("anything", 1));
        assert!(!NoProxy::parse("").matches("anything", 1));
        assert!(NoProxy::parse("0.0.0.0/0").matches("8.8.8.8", 1));
    }

    #[test]
    fn proxy_parsing() {
        let p = Proxy::parse("user:p%40ss@proxy.local:3128").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("proxy.local", 3128));
        assert!(p.auth.unwrap().is_sensitive());
        assert!(Proxy::parse("socks5://proxy:1080").is_err());
    }
}
