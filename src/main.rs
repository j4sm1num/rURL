// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;
use rurl::Args;
use rurl::error::{Error, Stage};

fn report(err: &Error) {
    match err {
        // `rurl ... | head`: the reader is gone, which is not an error.
        Error::BrokenPipe => {}
        _ => {
            rurl::output::error(&err.to_string());
            if let Some(hint) = err.hint() {
                eprintln!("  hint: {hint}");
            }
        }
    }
}

fn main() -> ExitCode {
    let argv = match rurl::cli::config::apply(std::env::args_os().collect()) {
        Ok(a) => a,
        Err(e) => {
            report(&e);
            return ExitCode::from(e.exit_code());
        }
    };
    let args = match Args::try_parse_from(argv) {
        Ok(a) => a,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() {
                rurl::error::exit::USAGE
            } else {
                0
            });
        }
    };

    // One request at a time: a single-threaded runtime starts faster and
    // uses less memory than a multi-threaded scheduler.
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            report(&Error::io("cannot start the async runtime", e));
            return ExitCode::from(rurl::error::exit::GENERIC);
        }
    };

    let total_timeout = args.timeout;
    let result = runtime.block_on(async move {
        let work = async move {
            match total_timeout {
                Some(limit) => tokio::time::timeout(limit, rurl::run(args))
                    .await
                    .unwrap_or(Err(Error::Timeout(Stage::Total))),
                None => rurl::run(args).await,
            }
        };
        // Dropping `work` on Ctrl-C runs destructors, which remove partial
        // download files.
        tokio::select! {
            r = work => r,
            _ = tokio::signal::ctrl_c() => Err(Error::Interrupted),
        }
    });
    // Do not wait for blocking tasks (e.g. a pending stdin read).
    runtime.shutdown_background();

    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            if matches!(e, Error::Interrupted) {
                eprintln!();
            }
            report(&e);
            ExitCode::from(e.exit_code())
        }
    }
}
