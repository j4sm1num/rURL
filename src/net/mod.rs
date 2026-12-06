// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Networking: name resolution, connection racing, proxies and TLS.

pub mod connector;
pub mod dns;
pub mod happy_eyeballs;
pub mod proxy;
pub mod tls;
