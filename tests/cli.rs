// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! End-to-end tests: the real binary against an in-process server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use common::{TestServer, range_data, rurl};
use predicates::prelude::*;

fn echo_json(output: &[u8]) -> serde_json::Value {
    serde_json::from_slice(output)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(output)))
}

// ---- basics -----------------------------------------------------------------

#[test]
fn get_prints_raw_body_in_pipe() {
    let s = TestServer::start();
    rurl()
        .arg(s.url("/json"))
        .assert()
        .success()
        .stdout(r#"{"hello":"world","n":1e400}"#);
}

#[test]
fn pretty_format_preserves_numbers() {
    let s = TestServer::start();
    rurl()
        .args(["--pretty=format", &s.url("/json")])
        .assert()
        .success()
        .stdout("{\n    \"hello\": \"world\",\n    \"n\": 1e400\n}\n");
}

#[test]
fn headers_only() {
    let s = TestServer::start();
    rurl()
        .args(["-h", &s.url("/text")])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("HTTP/1.1 200 OK\n"))
        .stdout(predicate::str::contains("Content-Type: text/plain"))
        .stdout(predicate::str::contains("plain text").not());
}

#[test]
fn json_items_build_a_post() {
    let s = TestServer::start();
    let out = rurl()
        .args([&s.url("/echo"), "name=Ann", "age:=31", "X-Test:yes", "q==a b"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    assert_eq!(v["method"], "POST");
    assert_eq!(v["uri"], "/echo?q=a+b");
    assert_eq!(v["body"], r#"{"name":"Ann","age":31}"#);
    assert_eq!(v["headers"]["content-type"], "application/json");
    assert_eq!(v["headers"]["x-test"], "yes");
    assert_eq!(
        v["headers"]["user-agent"],
        format!("rurl/{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(v["headers"]["accept-encoding"], "gzip, deflate, br, zstd");
}

#[test]
fn form_and_explicit_method() {
    let s = TestServer::start();
    let out = rurl()
        .args(["-f", "PATCH", &s.url("/echo"), "a=1 2", "b=x&y"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    assert_eq!(v["method"], "PATCH");
    assert_eq!(v["body"], "a=1+2&b=x%26y");
    assert_eq!(v["headers"]["content-type"], "application/x-www-form-urlencoded");
}

#[test]
fn multipart_upload_streams_file() {
    let s = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "file contents").unwrap();
    let out = rurl()
        .args([&s.url("/echo"), "title=Hi", &format!("doc@{}", file.display())])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    let body = v["body"].as_str().unwrap();
    assert!(
        v["headers"]["content-type"]
            .as_str()
            .unwrap()
            .starts_with("multipart/form-data; boundary=rurl-")
    );
    assert!(body.contains("name=\"title\"\r\n\r\nHi\r\n"));
    assert!(body.contains("filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nfile contents\r\n"));
    assert_eq!(
        v["headers"]["content-length"]
            .as_str()
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        body.len()
    );
}

#[test]
fn raw_body_from_stdin() {
    let s = TestServer::start();
    let out = rurl()
        .args(["--raw", "@-", &s.url("/echo"), "Content-Type:text/plain"])
        .write_stdin("streamed from stdin")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    assert_eq!(v["method"], "POST");
    assert_eq!(v["body"], "streamed from stdin");
}

#[test]
fn gzip_is_decoded() {
    let s = TestServer::start();
    rurl()
        .arg(s.url("/gzip"))
        .assert()
        .success()
        .stdout("decompressed content\n");
}

#[test]
fn decoded_size_limit() {
    let s = TestServer::start();
    rurl()
        .args(["--max-decoded-size", "1M", &s.url("/zeros-gzip")])
        .assert()
        .code(10)
        .stderr(predicate::str::contains("size limit"));
}

// ---- status codes & errors ----------------------------------------------------

#[test]
fn check_status_exit_codes() {
    let s = TestServer::start();
    rurl().arg(s.url("/status/404")).assert().code(0);
    rurl()
        .args(["--check-status", &s.url("/status/404")])
        .assert()
        .code(4);
    rurl()
        .args(["--check-status", &s.url("/status/503")])
        .assert()
        .code(5);
    rurl()
        .args(["--check-status", &s.url("/redirect")])
        .assert()
        .code(3);
}

#[test]
fn connection_refused_is_network_error() {
    // Bind and drop to obtain a port that is (very likely) closed.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    rurl()
        .arg(format!("http://127.0.0.1:{port}/"))
        .assert()
        .code(6)
        .stderr(predicate::str::contains(format!(
            "failed to connect to 127.0.0.1:{port}: "
        )))
        .stderr(predicate::str::contains(format!("127.0.0.1:{port}: 127.0.0.1")).not());
}

#[test]
fn h2_prior_knowledge_through_a_proxy_is_refused() {
    rurl()
        .args([
            "--proxy",
            "http://127.0.0.1:9",
            "--http2-prior-knowledge",
            "http://example.com/",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cannot be used through an HTTP proxy"));
}

#[test]
fn invalid_item_is_usage_error() {
    rurl()
        .args(["--offline", "example.com", "bogus"])
        .assert()
        .code(2);
    rurl().args(["--offline", "ftp://example.com"]).assert().code(2);
}

#[test]
fn read_and_total_timeouts() {
    let s = TestServer::start();
    rurl()
        .args(["--read-timeout", "500ms", &s.url("/slow")])
        .assert()
        .code(8)
        .stderr(predicate::str::contains("timed out"));
    rurl()
        .args(["--timeout", "500ms", &s.url("/slow")])
        .assert()
        .code(8);
}

#[test]
fn retries_transient_failures() {
    let s = TestServer::start();
    rurl()
        .args(["--retry", "2", &s.url("/flaky")])
        .assert()
        .success()
        .stdout("recovered\n")
        .stderr(predicate::str::contains("retrying"));
}

#[test]
fn does_not_retry_post_by_default() {
    let s = TestServer::start();
    rurl()
        .args(["--retry", "2", "--check-status", "POST", &s.url("/flaky")])
        .assert()
        .code(5);
}

// ---- redirects ------------------------------------------------------------------

#[test]
fn redirects_only_with_follow() {
    let s = TestServer::start();
    rurl()
        .arg(s.url("/redirect?to=/text"))
        .assert()
        .success()
        .stdout("");
    rurl()
        .args(["-F", &s.url("/redirect?to=/text")])
        .assert()
        .success()
        .stdout("plain text\n");
    rurl().args(["-F", &s.url("/loop")]).assert().code(9);
}

#[test]
fn credentials_are_not_forwarded_cross_origin() {
    let s = TestServer::start();
    // Same origin: credentials kept.
    let out = rurl()
        .args(["-F", "-a", "user:pass", &s.url("/redirect?to=/echo")])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(echo_json(&out)["headers"]["authorization"], "Basic dXNlcjpwYXNz");

    // Different host name: credentials and cookies dropped.
    let target = format!("http://localhost:{}/echo", s.port());
    let out = rurl()
        .args([
            "-F",
            "-a",
            "user:pass",
            "--resolve",
            &s.resolve_arg(),
            &s.url(&format!("/redirect?to={target}")),
            "Cookie:session=secret",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    assert!(v["headers"].get("authorization").is_none(), "{v}");
    assert!(v["headers"].get("cookie").is_none(), "{v}");
}

#[test]
fn post_303_becomes_get_without_body() {
    let s = TestServer::start();
    let out = rurl()
        .args(["-F", &s.url("/redirect?to=/echo&code=303"), "a=b"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    assert_eq!(v["method"], "GET");
    assert_eq!(v["body"], "");
    assert!(v["headers"].get("content-type").is_none());
}

#[test]
fn post_307_keeps_method_and_body() {
    let s = TestServer::start();
    let out = rurl()
        .args(["-F", &s.url("/redirect?to=/echo&code=307"), "a=b"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v = echo_json(&out);
    assert_eq!(v["method"], "POST");
    assert_eq!(v["body"], r#"{"a":"b"}"#);
}

// ---- downloads ----------------------------------------------------------------------

#[test]
fn download_sanitizes_server_filename_and_never_clobbers() {
    let s = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        rurl()
            .current_dir(dir.path())
            .args(["-d", &s.url("/download")])
            .assert()
            .success()
            .stderr(predicate::str::contains("Saved to"));
    }
    assert_eq!(std::fs::read(dir.path().join("evil.txt")).unwrap(), b"data");
    assert_eq!(std::fs::read(dir.path().join("evil-1.txt")).unwrap(), b"data");
    assert!(!dir.path().parent().unwrap().join("evil.txt").exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".rurl-part"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn output_refuses_to_overwrite() {
    let s = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.bin");
    std::fs::write(&out, "keep me").unwrap();
    rurl()
        .args(["-o", out.to_str().unwrap(), &s.url("/download")])
        .assert()
        .code(2);
    assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
    rurl()
        .args(["--overwrite", "-o", out.to_str().unwrap(), &s.url("/download")])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out).unwrap(), b"data");
}

#[test]
fn output_dash_writes_body_to_stdout() {
    let s = TestServer::start();
    rurl()
        .args(["-o", "-", &s.url("/download")])
        .assert()
        .success()
        .stdout("data")
        .stderr(predicate::str::contains("Saved").not());
    rurl()
        .args(["-c", "-o", "-", &s.url("/download")])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--continue needs a regular file"));
}

#[cfg(unix)]
#[test]
fn output_to_a_device_writes_in_place() {
    let s = TestServer::start();
    rurl()
        .args(["-o", "/dev/null", &s.url("/download")])
        .assert()
        .success()
        .stderr(predicate::str::contains("Wrote 4 B"));
    assert!(!std::fs::metadata("/dev/null").unwrap().is_file());
}

#[test]
fn error_responses_are_not_saved() {
    let s = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("x");
    rurl()
        .args(["-o", out.to_str().unwrap(), &s.url("/status/404")])
        .assert()
        .code(4);
    assert!(!out.exists());
}

#[test]
fn resume_download() {
    let s = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("big.bin");
    let data = range_data();
    std::fs::write(dir.path().join(".big.bin.rurl-part"), &data[..300]).unwrap();
    std::fs::write(dir.path().join(".big.bin.rurl-part.meta"), "\"v1\"").unwrap();
    rurl()
        .args(["-c", "-o", out.to_str().unwrap(), &s.url("/range")])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out).unwrap(), data);
    assert!(!dir.path().join(".big.bin.rurl-part").exists());
}

#[cfg(unix)]
#[test]
fn ctrl_c_removes_partial_download() {
    use std::time::{Duration, Instant};

    let s = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("partial.bin");
    let part = dir.path().join(".partial.bin.rurl-part");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_rurl"))
        .args([
            "--ignore-config",
            "--no-proxy",
            "-q",
            "-o",
            out.to_str().unwrap(),
            &s.url("/stream-slow"),
        ])
        .spawn()
        .unwrap();

    // Wait until the partial file exists (the response has started), then
    // give the first chunk time to arrive.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !part.exists() {
        assert!(Instant::now() < deadline, "download never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    let status = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = child.wait().unwrap();
    assert_eq!(exit.code(), Some(130));
    assert!(!part.exists(), "partial file must be removed");
    assert!(!out.exists());
}

#[test]
fn binary_body_is_written_raw_to_pipe() {
    let s = TestServer::start();
    rurl()
        .arg(s.url("/binary"))
        .assert()
        .success()
        .stdout(predicate::eq(&b"\x00\x01\x02\xff"[..]));
}

// ---- offline / printing -------------------------------------------------------------

#[test]
fn offline_masks_credentials() {
    rurl()
        .args(["--offline", "-a", "alice:s3cret", "PUT", "example.com/x", "k=v"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("PUT /x HTTP/1.1\n"))
        .stdout(predicate::str::contains("Authorization: Basic ****"))
        .stdout(predicate::str::contains("s3cret").not())
        .stdout(predicate::str::contains("Host: example.com"))
        .stdout(predicate::str::contains(r#"{"k":"v"}"#));
    rurl()
        .args(["--offline", "--show-secrets", "-a", "alice:s3cret", "example.com"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Basic YWxpY2U6czNjcmV0"));
}

#[test]
fn verbose_shows_both_sides() {
    let s = TestServer::start();
    rurl()
        .args(["-v", &s.url("/text")])
        .assert()
        .success()
        .stdout(predicate::str::contains("GET /text HTTP/1.1"))
        .stdout(predicate::str::contains("HTTP/1.1 200 OK"))
        .stdout(predicate::str::contains("plain text"))
        .stderr(predicate::str::contains("* Connected to 127.0.0.1"));
}

// ---- TLS ------------------------------------------------------------------------------

#[test]
fn tls_with_custom_ca_negotiates_http2() {
    let s = TestServer::start_tls();
    let tls = s.tls.as_ref().unwrap();
    let verify = format!("--verify={}", tls.ca_pem_path.display());
    rurl()
        .args(["-v", &verify, "--resolve", &s.resolve_arg(), &s.url("/text")])
        .assert()
        .success()
        .stdout(predicate::str::contains("HTTP/2 200 OK"))
        .stdout(predicate::str::contains("plain text"))
        .stderr(predicate::str::contains("ALPN h2"));
    rurl()
        .args([
            "-h",
            "--http1.1",
            &verify,
            "--resolve",
            &s.resolve_arg(),
            &s.url("/text"),
        ])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("HTTP/1.1 200 OK"));
}

#[test]
fn tls_rejects_unknown_ca() {
    let s = TestServer::start_tls();
    rurl()
        .args(["--resolve", &s.resolve_arg(), &s.url("/text")])
        .assert()
        .code(7)
        .stderr(predicate::str::contains("hint"));
}

#[test]
fn tls_insecure_mode_warns() {
    let s = TestServer::start_tls();
    rurl()
        .args(["--verify=no", "--resolve", &s.resolve_arg(), &s.url("/text")])
        .assert()
        .success()
        .stderr(predicate::str::contains("verification is DISABLED"));
}

#[test]
fn tls_public_key_pinning() {
    let s = TestServer::start_tls();
    let tls = s.tls.as_ref().unwrap();
    let verify = format!("--verify={}", tls.ca_pem_path.display());
    rurl()
        .args([
            &verify,
            "--pin",
            &tls.spki_pin,
            "--resolve",
            &s.resolve_arg(),
            &s.url("/text"),
        ])
        .assert()
        .success();
    let wrong = format!("sha256//{}", "A".repeat(43) + "=");
    rurl()
        .args([
            &verify,
            "--pin",
            &wrong,
            "--resolve",
            &s.resolve_arg(),
            &s.url("/text"),
        ])
        .assert()
        .code(7)
        .stderr(predicate::str::contains("pin"));
}

#[test]
fn https_to_http_redirect_is_refused() {
    let plain = TestServer::start();
    let s = TestServer::start_tls();
    let tls = s.tls.as_ref().unwrap();
    let verify = format!("--verify={}", tls.ca_pem_path.display());
    let target = plain.url("/text");
    rurl()
        .args([
            "-F",
            &verify,
            "--resolve",
            &s.resolve_arg(),
            &s.url(&format!("/redirect?to={target}")),
        ])
        .assert()
        .code(9)
        .stderr(predicate::str::contains("downgrade"));
    rurl()
        .args([
            "-F",
            "--allow-insecure-redirect",
            &verify,
            "--resolve",
            &s.resolve_arg(),
            &s.url(&format!("/redirect?to={target}")),
        ])
        .assert()
        .success()
        .stdout("plain text\n");
}
