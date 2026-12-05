// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! rustls client configuration: platform or custom-CA verification, optional
//! public-key pinning, client certificates and ALPN.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use crate::cli::args::TlsVersion;
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verify {
    /// The operating system's trust store and policy (default).
    Platform,
    /// Only the CAs in this PEM bundle.
    CaFile(PathBuf),
    /// No verification at all (`--verify=no`).
    Insecure,
}

impl Verify {
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" | "on" => Verify::Platform,
            "no" | "false" | "0" | "off" => Verify::Insecure,
            _ => Verify::CaFile(PathBuf::from(s)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alpn {
    /// Offer h2 and http/1.1.
    Any,
    Http1Only,
    Http2Only,
}

#[derive(Debug, Clone)]
pub struct TlsOptions {
    pub verify: Verify,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
    pub min_version: TlsVersion,
    pub pins: Vec<[u8; 32]>,
    pub alpn: Alpn,
}

/// Parse `sha256//BASE64` pins (several may be separated by `;`).
pub fn parse_pins(raw: &[String]) -> Result<Vec<[u8; 32]>> {
    let mut out = Vec::new();
    for entry in raw.iter().flat_map(|r| r.split(';')) {
        let entry = entry.trim();
        let b64 = entry
            .strip_prefix("sha256//")
            .ok_or_else(|| Error::usage(format!("invalid pin '{entry}': expected sha256//BASE64")))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| Error::usage(format!("invalid pin '{entry}': {e}")))?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::usage(format!("invalid pin '{entry}': a SHA-256 hash is 32 bytes")))?;
        out.push(arr);
    }
    Ok(out)
}

pub fn build_config(opts: &TlsOptions) -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let versions: &[&'static rustls::SupportedProtocolVersion] = match opts.min_version {
        TlsVersion::V1_3 => &[&rustls::version::TLS13],
        TlsVersion::V1_2 => &[&rustls::version::TLS13, &rustls::version::TLS12],
    };
    let tls_err = |e: rustls::Error| Error::usage(format!("TLS configuration error: {e}"));

    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .map_err(tls_err)?;

    let base: Arc<dyn ServerCertVerifier> = match &opts.verify {
        Verify::Platform => {
            Arc::new(rustls_platform_verifier::Verifier::new(provider.clone()).map_err(tls_err)?)
        }
        Verify::CaFile(path) => {
            let roots = load_roots(path)?;
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|e| Error::usage(format!("TLS configuration error: {e}")))?
        }
        Verify::Insecure => Arc::new(NoVerification {
            algorithms: provider.signature_verification_algorithms,
        }),
    };
    let verifier: Arc<dyn ServerCertVerifier> = if opts.pins.is_empty() {
        base
    } else {
        Arc::new(PinningVerifier {
            inner: base,
            pins: opts.pins.clone(),
        })
    };

    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    let mut config = match &opts.client_cert {
        Some(cert_path) => {
            let certs = load_certs(cert_path)?;
            let key_path = opts.client_key.as_deref().unwrap_or(cert_path);
            let key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| {
                Error::usage(format!(
                    "cannot load private key from '{}': {e}",
                    key_path.display()
                ))
            })?;
            builder.with_client_auth_cert(certs, key).map_err(tls_err)?
        }
        None => builder.with_no_client_auth(),
    };

    config.alpn_protocols = match opts.alpn {
        Alpn::Any => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
        Alpn::Http1Only => vec![b"http/1.1".to_vec()],
        Alpn::Http2Only => vec![b"h2".to_vec()],
    };
    // 0-RTT data can be replayed by an attacker; never send it.
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let certs: Vec<_> = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect)
        .map_err(|e| Error::usage(format!("cannot load certificates from '{}': {e}", path.display())))?;
    if certs.is_empty() {
        return Err(Error::usage(format!(
            "no certificates found in '{}'",
            path.display()
        )));
    }
    Ok(certs)
}

fn load_roots(path: &Path) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(load_certs(path)?);
    if added == 0 {
        return Err(Error::usage(format!(
            "no usable CA certificates in '{}'",
            path.display()
        )));
    }
    Ok(roots)
}

/// SHA-256 of the DER-encoded `SubjectPublicKeyInfo` of a certificate.
pub fn spki_sha256(cert: &CertificateDer<'_>) -> Option<[u8; 32]> {
    let ee = webpki::EndEntityCert::try_from(cert).ok()?;
    let spki = ee.subject_public_key_info();
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, spki.as_ref());
    digest.as_ref().try_into().ok()
}

/// Wraps a verifier and additionally requires the leaf key to match a pin.
#[derive(Debug)]
struct PinningVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    pins: Vec<[u8; 32]>,
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)?;
        match spki_sha256(end_entity) {
            Some(hash) if self.pins.contains(&hash) => Ok(ServerCertVerified::assertion()),
            Some(hash) => Err(rustls::Error::General(format!(
                "certificate public key does not match any --pin (server key is sha256//{})",
                base64::engine::general_purpose::STANDARD.encode(hash)
            ))),
            None => Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            )),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// `--verify=no`: accept any certificate. Handshake signatures are still
/// checked so the connection is at least bound to the presented key.
#[derive(Debug)]
struct NoVerification {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for NoVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Human-readable description of a TLS failure.
pub fn describe_error(err: &std::io::Error) -> String {
    if let Some(inner) = err.get_ref()
        && let Some(tls) = inner.downcast_ref::<rustls::Error>()
    {
        return match tls {
            rustls::Error::InvalidCertificate(c) => format!("invalid peer certificate: {c:?}"),
            other => other.to_string(),
        };
    }
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins() {
        let pin = format!(
            "sha256//{}",
            base64::engine::general_purpose::STANDARD.encode([7u8; 32])
        );
        assert_eq!(parse_pins(&[pin]).unwrap(), vec![[7u8; 32]]);
        assert!(parse_pins(&["sha1//AAAA".into()]).is_err());
        assert!(parse_pins(&["sha256//AAAA".into()]).is_err());
    }

    #[test]
    fn verify_modes() {
        assert_eq!(Verify::parse("yes"), Verify::Platform);
        assert_eq!(Verify::parse("NO"), Verify::Insecure);
        assert_eq!(Verify::parse("/etc/ca.pem"), Verify::CaFile("/etc/ca.pem".into()));
    }

    #[test]
    fn builds_default_config() {
        let cfg = build_config(&TlsOptions {
            verify: Verify::Platform,
            client_cert: None,
            client_key: None,
            min_version: TlsVersion::V1_2,
            pins: vec![],
            alpn: Alpn::Any,
        })
        .unwrap();
        assert_eq!(cfg.alpn_protocols, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
        assert!(!cfg.enable_early_data);
    }
}
