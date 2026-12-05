// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! In-process test server (HTTP/1.1 + HTTP/2, optional TLS) for end-to-end tests.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::AsyncReadExt;

pub const RANGE_DATA_LEN: usize = 1000;

pub fn range_data() -> Vec<u8> {
    (0..RANGE_DATA_LEN).map(|i| b'a' + (i % 26) as u8).collect()
}

#[derive(Default)]
struct State {
    flaky: AtomicUsize,
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub tls: Option<TlsMaterial>,
    _rt: std::thread::JoinHandle<()>,
}

pub struct TlsMaterial {
    pub ca_pem_path: PathBuf,
    pub spki_pin: String,
    _dir: tempfile::TempDir,
}

impl TestServer {
    pub fn url(&self, path: &str) -> String {
        let scheme = if self.tls.is_some() { "https" } else { "http" };
        let host = if self.tls.is_some() {
            "localhost".to_owned()
        } else {
            self.addr.ip().to_string()
        };
        format!("{scheme}://{host}:{}{path}", self.addr.port())
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `--resolve` argument mapping `localhost` to the server.
    pub fn resolve_arg(&self) -> String {
        format!("localhost:{}:127.0.0.1", self.addr.port())
    }

    pub fn start() -> Self {
        Self::start_inner(false)
    }

    pub fn start_tls() -> Self {
        Self::start_inner(true)
    }

    fn start_inner(tls: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let material = tls.then(make_tls);
        let acceptor = material
            .as_ref()
            .map(|(_, cfg)| tokio_rustls::TlsAcceptor::from(cfg.clone()));
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(listener.local_addr().unwrap()).unwrap();
                let state = Arc::new(State::default());
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let state = state.clone();
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        let svc = service_fn(move |req| handle(req, state.clone()));
                        let builder = auto::Builder::new(TokioExecutor::new());
                        match acceptor {
                            Some(acc) => {
                                if let Ok(tls) = acc.accept(stream).await {
                                    let _ = builder.serve_connection(TokioIo::new(tls), svc).await;
                                }
                            }
                            None => {
                                let _ = builder.serve_connection(TokioIo::new(stream), svc).await;
                            }
                        }
                    });
                }
            });
        });
        let addr = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        TestServer {
            addr,
            tls: material.map(|(m, _)| m),
            _rt: handle,
        }
    }
}

fn make_tls() -> (TlsMaterial, Arc<rustls::ServerConfig>) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};

    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "rurl test CA");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);

    let leaf_key = KeyPair::generate().unwrap();
    let leaf_params = CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()]).unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let ca_pem_path = dir.path().join("ca.pem");
    std::fs::write(&ca_pem_path, ca_cert.pem()).unwrap();

    let leaf_der = leaf.der().clone();
    let pin = {
        use base64::Engine as _;
        let hash = rurl::net::tls::spki_sha256(&leaf_der).unwrap();
        format!(
            "sha256//{}",
            base64::engine::general_purpose::STANDARD.encode(hash)
        )
    };

    let key_der = rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf_der], key_der)
        .unwrap();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    (
        TlsMaterial {
            ca_pem_path,
            spki_pin: pin,
            _dir: dir,
        },
        Arc::new(cfg),
    )
}

fn resp(status: u16, ct: &str, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ct)
        .body(Full::new(body.into()))
        .unwrap()
}

async fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = async_compression::tokio::bufread::GzipEncoder::new(data);
    let mut out = Vec::new();
    enc.read_to_end(&mut out).await.unwrap();
    out
}

fn query_param(req: &Request<Incoming>, key: &str) -> Option<String> {
    let q = req.uri().query()?;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

type TestBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn handle(req: Request<Incoming>, state: Arc<State>) -> Result<Response<TestBody>, Infallible> {
    if req.uri().path() == "/stream-slow" {
        // 64 KiB immediately, then nothing for a long time.
        let first = futures_util::stream::once(async {
            Ok::<_, Infallible>(hyper::body::Frame::data(Bytes::from(vec![b'x'; 64 * 1024])))
        });
        let stall = futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok::<_, Infallible>(hyper::body::Frame::data(Bytes::from_static(b"end")))
        });
        let body = http_body_util::StreamBody::new(futures_util::StreamExt::chain(first, stall));
        return Ok(Response::builder()
            .header(header::CONTENT_LENGTH, 64 * 1024 + 3)
            .body(BodyExt::boxed(body))
            .unwrap());
    }
    let r = handle_full(req, state).await?;
    Ok(r.map(BodyExt::boxed))
}

async fn handle_full(req: Request<Incoming>, state: Arc<State>) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_owned();
    let r = match path.as_str() {
        "/json" => resp(200, "application/json", r#"{"hello":"world","n":1e400}"#),
        "/text" => resp(200, "text/plain", "plain text\n"),
        "/echo" => {
            let method = req.method().to_string();
            let version = format!("{:?}", req.version());
            let uri = req.uri().to_string();
            let mut headers = serde_json::Map::new();
            for (k, v) in req.headers() {
                headers.insert(
                    k.to_string(),
                    serde_json::Value::String(String::from_utf8_lossy(v.as_bytes()).into()),
                );
            }
            let body = req.into_body().collect().await.unwrap().to_bytes();
            let out = serde_json::json!({
                "method": method,
                "version": version,
                "uri": uri,
                "headers": headers,
                "body": String::from_utf8_lossy(&body),
            });
            resp(200, "application/json", out.to_string())
        }
        "/redirect" => {
            let to = query_param(&req, "to").unwrap_or_else(|| "/json".into());
            let code: u16 = query_param(&req, "code")
                .and_then(|c| c.parse().ok())
                .unwrap_or(302);
            Response::builder()
                .status(code)
                .header(header::LOCATION, to)
                .body(Full::new(Bytes::new()))
                .unwrap()
        }
        "/loop" => Response::builder()
            .status(302)
            .header(header::LOCATION, "/loop")
            .body(Full::new(Bytes::new()))
            .unwrap(),
        "/gzip" => {
            let body = gzip(b"decompressed content\n").await;
            Response::builder()
                .header(header::CONTENT_TYPE, "text/plain")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Full::new(Bytes::from(body)))
                .unwrap()
        }
        "/zeros-gzip" => {
            let body = gzip(&vec![b'0'; 8 << 20]).await;
            Response::builder()
                .header(header::CONTENT_TYPE, "text/plain")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Full::new(Bytes::from(body)))
                .unwrap()
        }
        "/download" => Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"../../evil.txt\"",
            )
            .body(Full::new(Bytes::from_static(b"data")))
            .unwrap(),
        "/binary" => resp(
            200,
            "application/octet-stream",
            Bytes::from_static(b"\x00\x01\x02\xff"),
        ),
        "/slow" => {
            tokio::time::sleep(Duration::from_secs(3)).await;
            resp(200, "text/plain", "late\n")
        }
        "/flaky" => {
            if state.flaky.fetch_add(1, Ordering::SeqCst) == 0 {
                Response::builder()
                    .status(503)
                    .header(header::RETRY_AFTER, "0")
                    .body(Full::new(Bytes::from_static(b"try again")))
                    .unwrap()
            } else {
                resp(200, "text/plain", "recovered\n")
            }
        }
        "/range" => {
            let data = range_data();
            let range = req
                .headers()
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let if_range_ok = req
                .headers()
                .get(header::IF_RANGE)
                .is_none_or(|v| v.as_bytes() == b"\"v1\"");
            match range.and_then(|r| {
                r.strip_prefix("bytes=")
                    .and_then(|r| r.strip_suffix('-'))
                    .and_then(|s| s.parse::<usize>().ok())
            }) {
                Some(start) if if_range_ok && start < data.len() => Response::builder()
                    .status(206)
                    .header(header::ETAG, "\"v1\"")
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{}/{}", data.len() - 1, data.len()),
                    )
                    .body(Full::new(Bytes::from(data[start..].to_vec())))
                    .unwrap(),
                Some(start) if if_range_ok && start == data.len() => Response::builder()
                    .status(416)
                    .header(header::CONTENT_RANGE, format!("bytes */{}", data.len()))
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                _ => Response::builder()
                    .status(200)
                    .header(header::ETAG, "\"v1\"")
                    .body(Full::new(Bytes::from(data)))
                    .unwrap(),
            }
        }
        p if p.starts_with("/status/") => {
            let code: u16 = p.trim_start_matches("/status/").parse().unwrap_or(500);
            resp(code, "text/plain", format!("status {code}\n"))
        }
        _ => resp(404, "text/plain", "not found\n"),
    };
    let _ = StatusCode::OK;
    Ok(r)
}

/// `rurl` command with a clean, deterministic environment.
pub fn rurl() -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::new(env!("CARGO_BIN_EXE_rurl"));
    for var in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
        "no_proxy",
        "NO_PROXY",
        "RURL_AUTH",
        "RURL_CONFIG",
        "NETRC",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("NO_COLOR", "1")
        .arg("--ignore-config")
        .timeout(Duration::from_secs(30));
    cmd
}
