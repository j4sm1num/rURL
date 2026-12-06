// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Connection establishment: DNS -> Happy Eyeballs -> proxy tunnel -> TLS ->
//! HTTP/1.1 or HTTP/2 handshake, with a timing for every stage.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{timeout, timeout_at};
use tokio_rustls::client::TlsStream;
use url::Url;

use super::dns::Resolver;
use super::happy_eyeballs;
use super::proxy::{self, ProxySettings};
use super::tls::{self, TlsOptions};
use crate::cli::url::host_port;
use crate::client::timing::Timings;
use crate::error::{Error, Result, Stage};
use crate::request::body::ReqBody;

/// Largest response head (status line + headers) we accept.
pub const MAX_HEADER_BYTES: usize = 256 * 1024;
const MAX_HEADERS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpPref {
    Auto,
    Http1,
    Http2,
    Http2PriorKnowledge,
}

/// A transport that is either plain TCP or TLS over TCP.
#[derive(Debug)]
pub enum MaybeTls {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for MaybeTls {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_read(cx, buf),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MaybeTls {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_write(cx, buf),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_flush(cx),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_shutdown(cx),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            MaybeTls::Plain(s) => s.is_write_vectored(),
            MaybeTls::Tls(s) => s.is_write_vectored(),
        }
    }
}

/// What a failed connection was aimed at: `host:port (address)` for a name,
/// just the address for an IP literal.
fn connect_target(host: &str, port: u16, addr: Option<SocketAddr>) -> String {
    match (host.parse::<IpAddr>(), addr) {
        (Ok(ip), _) => SocketAddr::new(ip, port).to_string(),
        (Err(_), Some(addr)) => format!("{host}:{port} ({addr})"),
        (Err(_), None) => format!("{host}:{port}"),
    }
}

#[derive(Debug, Clone)]
pub struct TlsInfo {
    pub version: String,
    pub cipher: String,
    pub alpn: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ConnInfo {
    pub peer: SocketAddr,
    pub proxy: Option<String>,
    pub tls: Option<TlsInfo>,
    pub version: http::Version,
}

#[derive(Debug)]
pub enum Sender {
    H1(http1::SendRequest<ReqBody>),
    H2(http2::SendRequest<ReqBody>),
}

impl Sender {
    pub fn is_closed(&self) -> bool {
        match self {
            Sender::H1(s) => s.is_closed(),
            Sender::H2(s) => s.is_closed(),
        }
    }

    /// Wait (briefly) until the connection can take another request.
    pub async fn ready(&mut self) -> bool {
        let wait = async {
            match self {
                Sender::H1(s) => s.ready().await.is_ok(),
                Sender::H2(s) => s.ready().await.is_ok(),
            }
        };
        timeout(Duration::from_millis(100), wait).await.unwrap_or(false)
    }
}

#[derive(Debug)]
pub struct Connection {
    pub sender: Sender,
    pub info: ConnInfo,
    /// Requests must use absolute-form (`GET http://host/path`) because they
    /// go to a plain HTTP proxy.
    pub absolute_form: bool,
}

#[derive(Debug)]
pub struct Connector {
    resolver: Resolver,
    proxies: ProxySettings,
    tls_options: TlsOptions,
    tls_config: OnceLock<Arc<ClientConfig>>,
    connect_timeout: Duration,
    pref: HttpPref,
}

impl Connector {
    pub fn new(
        resolver: Resolver,
        proxies: ProxySettings,
        tls_options: TlsOptions,
        connect_timeout: Duration,
        pref: HttpPref,
    ) -> Self {
        Connector {
            resolver,
            proxies,
            tls_options,
            tls_config: OnceLock::new(),
            connect_timeout,
            pref,
        }
    }

    pub fn proxy_for(&self, url: &Url) -> Option<&proxy::Proxy> {
        self.proxies.for_url(url)
    }

    /// TLS configuration is built lazily: plain-http runs never touch the
    /// system trust store.
    fn tls_config(&self) -> Result<Arc<ClientConfig>> {
        if let Some(c) = self.tls_config.get() {
            return Ok(c.clone());
        }
        let cfg = tls::build_config(&self.tls_options)?;
        Ok(self.tls_config.get_or_init(|| cfg).clone())
    }

    pub async fn connect(&self, url: &Url, timings: &mut Timings) -> Result<Connection> {
        let (host, port) = host_port(url)?;
        let https = url.scheme() == "https";
        let proxy = self.proxies.for_url(url);
        let (dial_host, dial_port) = match proxy {
            Some(p) => (p.host.as_str(), p.port),
            None => (host.as_str(), port),
        };

        // Prior-knowledge HTTP/2 to a plain-http URL would be spoken to the
        // proxy itself, which forward proxies do not support.
        if !https && proxy.is_some() && self.pref == HttpPref::Http2PriorKnowledge {
            return Err(Error::usage(
                "--http2-prior-knowledge cannot be used through an HTTP proxy for http:// URLs \
                 (use https://, or bypass the proxy with --no-proxy)",
            ));
        }

        // Prepare TLS before touching the network, so configuration errors
        // (bad CA file, bad client key) are reported first.
        let tls_config = if https { Some(self.tls_config()?) } else { None };

        // DNS, TCP connect and the proxy CONNECT share one deadline.
        let deadline = tokio::time::Instant::now() + self.connect_timeout;

        let start = Instant::now();
        let addrs = timeout_at(deadline, self.resolver.resolve(dial_host, dial_port))
            .await
            .map_err(|_| Error::Timeout(Stage::Connect))??;
        timings.dns = Some(start.elapsed());

        let start = Instant::now();
        let (mut tcp, peer) = timeout_at(deadline, happy_eyeballs::connect(&addrs))
            .await
            .map_err(|_| Error::Timeout(Stage::Connect))?
            .map_err(|e| Error::Connect {
                target: connect_target(dial_host, dial_port, e.addr),
                source: e.source,
            })?;
        timings.connect = Some(start.elapsed());

        let mut info = ConnInfo {
            peer,
            proxy: proxy.map(proxy::Proxy::display),
            tls: None,
            version: http::Version::HTTP_11,
        };

        let (io, use_h2, absolute_form) = if let Some(config) = tls_config {
            if let Some(p) = proxy {
                timeout_at(deadline, proxy::connect_tunnel(&mut tcp, p, &host, port))
                    .await
                    .map_err(|_| Error::Timeout(Stage::Proxy))??;
            }
            let start = Instant::now();
            let server_name = ServerName::try_from(host.clone()).map_err(|_| Error::InvalidUrl {
                url: url.to_string(),
                reason: "host is not a valid TLS server name".into(),
            })?;
            let stream = timeout(
                self.connect_timeout,
                tokio_rustls::TlsConnector::from(config).connect(server_name, tcp),
            )
            .await
            .map_err(|_| Error::Timeout(Stage::Tls))?
            .map_err(|e| Error::Tls {
                host: host.clone(),
                message: tls::describe_error(&e),
            })?;
            timings.tls = Some(start.elapsed());

            let (_, session) = stream.get_ref();
            let alpn = session
                .alpn_protocol()
                .map(|p| String::from_utf8_lossy(p).into_owned());
            info.tls = Some(TlsInfo {
                version: session
                    .protocol_version()
                    .map(|v| format!("{v:?}").replace("TLSv1_", "TLSv1."))
                    .unwrap_or_default(),
                cipher: session
                    .negotiated_cipher_suite()
                    .map(|c| format!("{:?}", c.suite()))
                    .unwrap_or_default(),
                alpn: alpn.clone(),
            });
            let use_h2 = match self.pref {
                HttpPref::Http2PriorKnowledge => true,
                HttpPref::Http2 if alpn.as_deref() != Some("h2") => {
                    return Err(Error::Protocol(format!(
                        "{host} did not agree to use HTTP/2 (ALPN)"
                    )));
                }
                _ => alpn.as_deref() == Some("h2"),
            };
            (MaybeTls::Tls(Box::new(stream)), use_h2, false)
        } else {
            let use_h2 = self.pref == HttpPref::Http2PriorKnowledge;
            (MaybeTls::Plain(tcp), use_h2, proxy.is_some() && !use_h2)
        };

        let io = TokioIo::new(io);
        let sender = if use_h2 {
            let (sender, conn) = timeout(
                self.connect_timeout,
                http2::Builder::new(TokioExecutor::new())
                    .timer(TokioTimer::new())
                    .adaptive_window(true)
                    .max_header_list_size(u32::try_from(MAX_HEADER_BYTES).unwrap_or(u32::MAX))
                    .handshake(io),
            )
            .await
            .map_err(|_| Error::Timeout(Stage::Connect))??;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            info.version = http::Version::HTTP_2;
            Sender::H2(sender)
        } else {
            let (sender, conn) = http1::Builder::new()
                .max_headers(MAX_HEADERS)
                .max_buf_size(MAX_HEADER_BYTES)
                .handshake(io)
                .await?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            Sender::H1(sender)
        };

        Ok(Connection {
            sender,
            info,
            absolute_form,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_target_names_the_address_once() {
        let v4: SocketAddr = "10.0.0.1:443".parse().unwrap();
        assert_eq!(connect_target("10.0.0.1", 443, Some(v4)), "10.0.0.1:443");
        assert_eq!(connect_target("::1", 80, None), "[::1]:80");
        assert_eq!(
            connect_target("example.com", 443, Some(v4)),
            "example.com:443 (10.0.0.1:443)"
        );
        assert_eq!(connect_target("example.com", 443, None), "example.com:443");
    }
}
