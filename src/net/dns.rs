// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Name resolution through the system resolver (`getaddrinfo`, so
//! `/etc/hosts` and the OS configuration apply), with `--resolve` overrides
//! and address-family filtering.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Any,
    V4,
    V6,
}

#[derive(Debug, Clone)]
pub struct Resolver {
    overrides: HashMap<(String, u16), Vec<IpAddr>>,
    family: Family,
}

impl Resolver {
    /// `resolve` entries have the form `HOST:PORT:ADDR[,ADDR...]`; IPv6
    /// addresses may be bracketed.
    pub fn new(resolve: &[String], family: Family) -> Result<Self> {
        let mut overrides = HashMap::new();
        for entry in resolve {
            let bad = || Error::usage(format!("invalid --resolve '{entry}': expected HOST:PORT:ADDR"));
            let (host, rest) = entry.split_once(':').ok_or_else(bad)?;
            let (port, addrs) = rest.split_once(':').ok_or_else(bad)?;
            let port: u16 = port.parse().map_err(|_| bad())?;
            let addrs = addrs
                .split(',')
                .map(|a| {
                    a.trim()
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<IpAddr>()
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| bad())?;
            if host.is_empty() || addrs.is_empty() {
                return Err(bad());
            }
            overrides.insert((host.to_ascii_lowercase(), port), addrs);
        }
        Ok(Resolver { overrides, family })
    }

    pub async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        let addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else if let Some(ips) = self.overrides.get(&(host.to_ascii_lowercase(), port)) {
            ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect()
        } else {
            tokio::net::lookup_host((host, port))
                .await
                .map_err(|source| Error::Dns {
                    host: host.to_owned(),
                    source,
                })?
                .collect()
        };

        let filtered: Vec<SocketAddr> = addrs
            .into_iter()
            .filter(|a| match self.family {
                Family::Any => true,
                Family::V4 => a.is_ipv4(),
                Family::V6 => a.is_ipv6(),
            })
            .collect();
        if filtered.is_empty() {
            return Err(Error::Dns {
                host: host.to_owned(),
                source: io::Error::new(io::ErrorKind::NotFound, "no addresses of the requested family"),
            });
        }
        Ok(interleave(filtered))
    }
}

/// RFC 8305 §4: keep the resolver's preferred family first, then alternate.
pub fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else {
        return addrs;
    };
    let prefer_v6 = first.is_ipv6();
    let (preferred, other): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv6() == prefer_v6);
    let mut out = Vec::with_capacity(preferred.len() + other.len());
    let mut p = preferred.into_iter();
    let mut o = other.into_iter();
    loop {
        match (p.next(), o.next()) {
            (None, None) => break,
            (a, b) => {
                out.extend(a);
                out.extend(b);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaves_families() {
        let v6a: SocketAddr = "[::1]:80".parse().unwrap();
        let v6b: SocketAddr = "[::2]:80".parse().unwrap();
        let v4a: SocketAddr = "1.1.1.1:80".parse().unwrap();
        let v4b: SocketAddr = "2.2.2.2:80".parse().unwrap();
        assert_eq!(interleave(vec![v6a, v6b, v4a, v4b]), vec![v6a, v4a, v6b, v4b]);
        assert_eq!(interleave(vec![v4a, v6a, v6b]), vec![v4a, v6a, v6b]);
    }

    #[tokio::test]
    async fn overrides_and_literals() {
        let r = Resolver::new(&["example.com:443:127.0.0.1,[::1]".into()], Family::Any).unwrap();
        let a = r.resolve("EXAMPLE.com", 443).await.unwrap();
        assert_eq!(a.len(), 2);
        let r4 = Resolver::new(&["example.com:443:127.0.0.1,[::1]".into()], Family::V4).unwrap();
        assert_eq!(
            r4.resolve("example.com", 443).await.unwrap(),
            vec!["127.0.0.1:443".parse().unwrap()]
        );
        assert_eq!(
            r.resolve("10.0.0.1", 80).await.unwrap(),
            vec!["10.0.0.1:80".parse().unwrap()]
        );
        assert!(Resolver::new(&["bad".into()], Family::Any).is_err());
        assert!(Resolver::new(&["h:99999:1.1.1.1".into()], Family::Any).is_err());
    }
}
