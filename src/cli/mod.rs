// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Command-line interface: argument definitions, request items, URL handling
//! and the optional configuration file.

pub mod args;
pub mod config;
pub mod items;
pub mod url;

pub use args::Args;
