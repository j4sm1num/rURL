// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Happy Eyeballs v2 (RFC 8305) connection racing: start with the first
//! address, start the next one every 250 ms or as soon as an attempt fails,
//! and keep the first connection that succeeds.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::net::{TcpSocket, TcpStream};

pub const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

type Attempt = Pin<Box<dyn Future<Output = (SocketAddr, io::Result<TcpStream>)> + Send>>;

fn attempt(addr: SocketAddr) -> Attempt {
    Box::pin(async move { (addr, connect_one(addr).await) })
}

async fn connect_one(addr: SocketAddr) -> io::Result<TcpStream> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.set_keepalive(true)?;
    let stream = socket.connect(addr).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// All attempts failed: the error of the last one, and its address.
#[derive(Debug)]
pub struct ConnectError {
    pub addr: Option<SocketAddr>,
    pub source: io::Error,
}

/// Race connection attempts. The caller applies the overall timeout.
pub async fn connect(addrs: &[SocketAddr]) -> Result<(TcpStream, SocketAddr), ConnectError> {
    let mut queue = addrs.iter().copied();
    let mut pending: FuturesUnordered<Attempt> = FuturesUnordered::new();
    let mut last_err: Option<ConnectError> = None;

    if let Some(first) = queue.next() {
        pending.push(attempt(first));
    }

    while !pending.is_empty() {
        let has_more = queue.len() > 0;
        tokio::select! {
            Some((addr, result)) = pending.next() => match result {
                Ok(stream) => return Ok((stream, addr)),
                Err(e) => {
                    last_err = Some(ConnectError { addr: Some(addr), source: e });
                    // A failure lets the next attempt start immediately.
                    if let Some(next) = queue.next() {
                        pending.push(attempt(next));
                    }
                }
            },
            () = tokio::time::sleep(ATTEMPT_DELAY), if has_more => {
                if let Some(next) = queue.next() {
                    pending.push(attempt(next));
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| ConnectError {
        addr: None,
        source: io::Error::new(io::ErrorKind::NotFound, "no addresses to connect to"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn falls_back_to_working_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good = listener.local_addr().unwrap();
        // Port 1 on localhost is (almost certainly) closed: fails fast.
        let bad: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let (_s, addr) = connect(&[bad, good]).await.unwrap();
        assert_eq!(addr, good);
    }

    #[tokio::test]
    async fn reports_last_error() {
        let bad: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let err = connect(&[bad]).await.unwrap_err();
        assert_eq!(err.addr, Some(bad));
        assert!(!err.source.to_string().contains("127.0.0.1"));
        assert_eq!(connect(&[]).await.unwrap_err().addr, None);
    }
}
