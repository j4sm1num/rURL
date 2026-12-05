// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! HTTP client: sends one request over a pooled or new connection.

pub mod redirect;
pub mod retry;
pub mod timing;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_util::future::Either;
use http::header::{self, HeaderMap};
use http::{Method, Request, Response, Uri, Version};
use hyper::body::Incoming;
use url::Url;

use crate::cli::url as urlx;
use crate::error::{Error, Result, Stage};
use crate::net::connector::{ConnInfo, Connection, Connector, Sender};
use crate::request::body::ReqBody;
use timing::Timings;

type PoolKey = (String, String, u16);

#[derive(Debug)]
pub struct Exchange {
    pub response: Response<Incoming>,
    pub info: ConnInfo,
}

#[derive(Debug)]
pub struct Client {
    connector: Connector,
    pool: HashMap<PoolKey, Connection>,
    read_timeout: Option<Duration>,
}

impl Client {
    pub fn new(connector: Connector, read_timeout: Option<Duration>) -> Self {
        Client {
            connector,
            pool: HashMap::new(),
            read_timeout,
        }
    }

    async fn checkout(&mut self, key: &PoolKey) -> Option<Connection> {
        let mut conn = self.pool.remove(key)?;
        if conn.sender.is_closed() || !conn.sender.ready().await {
            return None;
        }
        Some(conn)
    }

    /// Send a request. `on_request` sees the exact request head (after the
    /// connection is known) before anything is written to the network.
    pub async fn send<F>(
        &mut self,
        url: &Url,
        method: &Method,
        mut headers: HeaderMap,
        body: ReqBody,
        timings: &mut Timings,
        on_request: F,
    ) -> Result<Exchange>
    where
        F: FnOnce(&http::request::Parts, &ConnInfo, bool) -> Result<()>,
    {
        let (host, port) = urlx::host_port(url)?;
        let key: PoolKey = (url.scheme().to_owned(), host, port);

        let (mut conn, reused) = match self.checkout(&key).await {
            Some(c) => (c, true),
            None => (self.connector.connect(url, timings).await?, false),
        };
        timings.reused = reused;

        let h2 = matches!(conn.sender, Sender::H2(_));
        let target = if h2 || conn.absolute_form {
            urlx::redact(url)
        } else {
            urlx::origin_form(url)
        };
        let uri: Uri = target.parse().map_err(|e| Error::InvalidUrl {
            url: target.clone(),
            reason: format!("{e}"),
        })?;
        if !h2 && !headers.contains_key(header::HOST) {
            let host = http::HeaderValue::from_str(&urlx::authority(url)).map_err(|_| Error::InvalidUrl {
                url: url.to_string(),
                reason: "host is not a valid header value".into(),
            })?;
            headers.insert(header::HOST, host);
        }
        if conn.absolute_form
            && let Some(auth) = self.connector_proxy_auth(url)
        {
            headers.insert(header::PROXY_AUTHORIZATION, auth);
        }

        let mut req = Request::builder()
            .method(method.clone())
            .uri(uri)
            .version(if h2 { Version::HTTP_2 } else { Version::HTTP_11 })
            .body(body)
            .map_err(|e| Error::usage(format!("cannot build request: {e}")))?;
        *req.headers_mut() = headers;

        let (parts, body) = req.into_parts();
        on_request(&parts, &conn.info, reused)?;
        let req = Request::from_parts(parts, body);

        let sent_at = Instant::now();
        let fut = match &mut conn.sender {
            Sender::H1(s) => Either::Left(s.send_request(req)),
            Sender::H2(s) => Either::Right(s.send_request(req)),
        };
        let info = conn.info.clone();
        // HTTP/2 connections can carry the next request immediately; an
        // HTTP/1.1 connection becomes ready once this response is consumed.
        self.pool.insert(key, conn);

        let response = match self.read_timeout {
            Some(limit) => tokio::time::timeout(limit, fut)
                .await
                .map_err(|_| Error::Timeout(Stage::Response))??,
            None => fut.await?,
        };
        timings.ttfb = Some(sent_at.elapsed());
        Ok(Exchange { response, info })
    }

    fn connector_proxy_auth(&self, url: &Url) -> Option<http::HeaderValue> {
        self.connector.proxy_for(url).and_then(|p| p.auth.clone())
    }
}
