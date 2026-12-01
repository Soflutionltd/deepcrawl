//! The proxy every engine sends its requests through, when the user names one.
//!
//! Behind a proxy it is the proxy that resolves host names, so the address policy
//! no longer sees where a request really goes. That is acceptable for a proxy out
//! on the public internet, whose private network is not the user's; it is not for
//! one on this machine or on the network behind it, which is refused.

use std::fmt;

use percent_encoding::percent_decode_str;
use url::Url;

use crate::guard::{AddressPolicy, GuardError, check_host, check_url};

/// Environment variable naming the proxy: `http://user:password@host:port`.
pub const PROXY_VARIABLE: &str = "DEEPCRAWL_PROXY";

/// Why the proxy named in the environment is not used. The value itself is never
/// repeated: it usually carries a password.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProxyError {
    #[error("{PROXY_VARIABLE} is not a URL: expected http://user:password@host:port")]
    Invalid,
    #[error("{PROXY_VARIABLE} uses the scheme \"{0}\": only http and https proxies are supported")]
    Scheme(String),
    #[error(
        "{PROXY_VARIABLE} points at {0}, a local or private address: only a proxy on the public internet is accepted, so that a page cannot be used to reach this machine or the network behind it"
    )]
    Private(String),
    #[error("the user name or the password of {PROXY_VARIABLE} is not valid UTF-8 once decoded")]
    Credentials,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    /// As given, user name and password included.
    url: Url,
    username: String,
    password: String,
}

/// The password stays out of logs and error messages.
impl fmt::Debug for Proxy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Proxy")
            .field("server", &self.server())
            .field("authenticated", &self.credentials().is_some())
            .finish()
    }
}

impl Proxy {
    /// The proxy of [`PROXY_VARIABLE`], `None` when the variable is unset or empty.
    pub async fn from_environment(policy: AddressPolicy) -> Result<Option<Self>, ProxyError> {
        match std::env::var(PROXY_VARIABLE) {
            Ok(raw) if !raw.trim().is_empty() => Self::parse(&raw, policy).await.map(Some),
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(ProxyError::Invalid),
        }
    }

    pub async fn parse(raw: &str, policy: AddressPolicy) -> Result<Self, ProxyError> {
        let url = Url::parse(raw.trim()).map_err(|_| ProxyError::Invalid)?;
        let decode = |part: &str| {
            percent_decode_str(part)
                .decode_utf8()
                .map(|decoded| decoded.into_owned())
                .map_err(|_| ProxyError::Credentials)
        };
        let username = decode(url.username())?;
        let password = decode(url.password().unwrap_or_default())?;

        // The address is judged like any address deepcrawl is asked to reach.
        let mut address = url.clone();
        let cleared = address.set_username("").and(address.set_password(None));
        if cleared.is_err() {
            return Err(ProxyError::Invalid);
        }
        let refusal = match check_url(&address, policy) {
            Ok(()) => check_host(&address, policy).await.err(),
            Err(refusal) => Some(refusal),
        };
        match refusal {
            None => Ok(Self {
                url,
                username,
                password,
            }),
            Some(GuardError::Scheme(scheme)) => Err(ProxyError::Scheme(scheme)),
            Some(GuardError::PrivateAddress(host)) => Err(ProxyError::Private(host)),
            Some(GuardError::Invalid(_) | GuardError::Credentials | GuardError::MissingHost) => {
                Err(ProxyError::Invalid)
            }
        }
    }

    /// The whole URL, credentials included, for the engines that take it in one piece.
    pub fn url_with_credentials(&self) -> &str {
        self.url.as_str()
    }

    /// `scheme://host:port`, without credentials.
    pub fn server(&self) -> String {
        let host = self.url.host_str().unwrap_or_default();
        match self.url.port_or_known_default() {
            Some(port) => format!("{}://{host}:{port}", self.url.scheme()),
            None => format!("{}://{host}", self.url.scheme()),
        }
    }

    /// User name and password, when the proxy asks for them.
    pub fn credentials(&self) -> Option<(&str, &str)> {
        (!self.username.is_empty() || !self.password.is_empty())
            .then_some((self.username.as_str(), self.password.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parsed(raw: &str) -> Result<Proxy, ProxyError> {
        Proxy::parse(raw, AddressPolicy::PublicOnly).await
    }

    #[tokio::test]
    async fn a_public_proxy_is_read_with_its_credentials() {
        let proxy = parsed(" http://buyer-1:p%40ss%3Aword@203.0.113.9:8080 ").await;
        // 203.0.113.0/24 is a documentation range, which the policy does not take for public.
        assert_eq!(proxy, Err(ProxyError::Private("203.0.113.9".to_owned())));

        let proxy = parsed("http://buyer-1:p%40ss%3Aword@1.1.1.1:8080")
            .await
            .expect("a public address is accepted");
        assert_eq!(proxy.server(), "http://1.1.1.1:8080");
        assert_eq!(proxy.credentials(), Some(("buyer-1", "p@ss:word")));
        assert_eq!(
            proxy.url_with_credentials(),
            "http://buyer-1:p%40ss%3Aword@1.1.1.1:8080/"
        );

        let open = parsed("https://1.1.1.1")
            .await
            .expect("no credentials is fine");
        assert_eq!(open.server(), "https://1.1.1.1:443");
        assert_eq!(open.credentials(), None);
    }

    #[tokio::test]
    async fn a_proxy_on_this_machine_or_network_is_refused() {
        for (raw, host) in [
            ("http://127.0.0.1:8080", "127.0.0.1"),
            ("http://user:secret@localhost:3128", "localhost"),
            ("http://10.0.0.2:8888", "10.0.0.2"),
            ("http://[::1]:8080", "::1"),
            ("http://192.168.1.1", "192.168.1.1"),
        ] {
            assert_eq!(
                parsed(raw).await,
                Err(ProxyError::Private(host.to_owned())),
                "{raw}"
            );
        }
    }

    #[tokio::test]
    async fn what_is_not_an_http_proxy_is_refused_without_repeating_its_password() {
        assert_eq!(
            parsed("socks5://user:secret@1.1.1.1:1080").await,
            Err(ProxyError::Scheme("socks5".to_owned()))
        );
        for raw in ["1.1.1.1:8080 secret", "http://", "not a url secret"] {
            let error = parsed(raw).await.expect_err("not a proxy URL");
            assert_eq!(error, ProxyError::Invalid, "{raw}");
            assert!(!error.to_string().contains("secret"));
        }
        assert_eq!(
            parsed("http://user:%ff@1.1.1.1").await,
            Err(ProxyError::Credentials)
        );
    }

    #[tokio::test]
    async fn the_password_is_not_shown_when_the_proxy_is_printed() {
        let proxy = parsed("http://buyer:hunter2@1.1.1.1:8080")
            .await
            .expect("a public address is accepted");
        let shown = format!("{proxy:?}");
        assert_eq!(
            shown,
            "Proxy { server: \"http://1.1.1.1:8080\", authenticated: true }"
        );
    }
}
