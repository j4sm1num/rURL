// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Credentials handling. Secrets live in `SecretString` (zeroized on drop),
//! and the produced header values are marked sensitive.

use base64::Engine as _;
use http::HeaderValue;
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

use crate::cli::args::AuthType;
use crate::error::{Error, Result};

#[derive(Debug)]
pub enum Credentials {
    Basic { user: String, password: SecretString },
    Bearer(SecretString),
}

impl Credentials {
    /// Build credentials from the `--auth` value. `@FILE` reads the value from
    /// a file; a missing password is prompted for on the terminal.
    pub fn from_arg(raw: &str, kind: AuthType) -> Result<Self> {
        let raw: Zeroizing<String> = if let Some(path) = raw.strip_prefix('@') {
            let text = std::fs::read_to_string(path)
                .map_err(|e| Error::io(format!("cannot read credentials file '{path}'"), e))?;
            Zeroizing::new(text.trim_end_matches(['\r', '\n']).to_owned())
        } else {
            Zeroizing::new(raw.to_owned())
        };

        match kind {
            AuthType::Bearer => {
                if raw.is_empty() {
                    return Err(Error::usage("empty bearer token"));
                }
                Ok(Credentials::Bearer(SecretString::from(raw.as_str())))
            }
            AuthType::Basic => {
                let (user, password) = match raw.split_once(':') {
                    Some((u, p)) => (u.to_owned(), SecretString::from(p)),
                    None => {
                        let prompt = format!("Password for user '{}': ", raw.as_str());
                        let p = rpassword::prompt_password(prompt)
                            .map_err(|e| Error::io("cannot read password from the terminal", e))?;
                        (raw.to_string(), SecretString::from(p))
                    }
                };
                if user.contains(':') {
                    return Err(Error::usage("user name must not contain ':'"));
                }
                Ok(Credentials::Basic { user, password })
            }
        }
    }

    pub fn basic(user: &str, password: &str) -> Self {
        Credentials::Basic {
            user: user.to_owned(),
            password: SecretString::from(password),
        }
    }

    /// The `Authorization` header value, marked sensitive.
    pub fn header_value(&self) -> Result<HeaderValue> {
        let value = match self {
            Credentials::Basic { user, password } => {
                let plain = Zeroizing::new(format!("{user}:{}", password.expose_secret()));
                Zeroizing::new(format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(plain.as_bytes())
                ))
            }
            Credentials::Bearer(token) => Zeroizing::new(format!("Bearer {}", token.expose_secret())),
        };
        let mut hv = HeaderValue::from_str(&value)
            .map_err(|_| Error::usage("credentials contain characters not allowed in a header"))?;
        hv.set_sensitive(true);
        Ok(hv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_header() {
        let c = Credentials::from_arg("user:pa:ss", AuthType::Basic).unwrap();
        let hv = c.header_value().unwrap();
        assert!(hv.is_sensitive());
        assert_eq!(hv.to_str().unwrap(), "Basic dXNlcjpwYTpzcw==");
    }

    #[test]
    fn bearer_header() {
        let c = Credentials::from_arg("tok", AuthType::Bearer).unwrap();
        assert_eq!(c.header_value().unwrap().to_str().unwrap(), "Bearer tok");
        assert!(Credentials::from_arg("", AuthType::Bearer).is_err());
    }

    #[test]
    fn rejects_header_injection() {
        let c = Credentials::from_arg("tok\r\nX: y", AuthType::Bearer).unwrap();
        assert!(c.header_value().is_err());
    }
}
