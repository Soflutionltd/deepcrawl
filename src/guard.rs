//! Keeps deepcrawl on the public internet.
//!
//! A page reader driven by an agent must not be usable to reach the machine it
//! runs on or the network behind it. Three checks cooperate: the URL itself
//! (scheme, credentials, literal addresses), every redirect target, and every
//! address a host name resolves to.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use spider::reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::{Host, Url};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GuardError {
    #[error("invalid URL \"{0}\"")]
    Invalid(String),
    #[error("unsupported URL scheme \"{0}\": only http and https are read")]
    Scheme(String),
    #[error("URLs carrying a username or a password are refused")]
    Credentials,
    #[error("the URL has no host")]
    MissingHost,
    #[error("{0} is a local or private address: deepcrawl only reads the public internet")]
    PrivateAddress(String),
}

/// Which addresses a request may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressPolicy {
    PublicOnly,
    /// Lets the tests talk to a server on the loopback interface.
    #[cfg(test)]
    PublicAndLoopback,
}

impl AddressPolicy {
    pub fn allows(self, address: IpAddr) -> bool {
        match self {
            Self::PublicOnly => is_public(address),
            #[cfg(test)]
            Self::PublicAndLoopback => address.is_loopback() || is_public(address),
        }
    }
}

pub fn parse_url(raw: &str, policy: AddressPolicy) -> Result<Url, GuardError> {
    let url = Url::parse(raw.trim()).map_err(|_| GuardError::Invalid(raw.to_owned()))?;
    check_url(&url, policy)?;
    Ok(url)
}

/// Checks everything that can be known without resolving the host name.
pub fn check_url(url: &Url, policy: AddressPolicy) -> Result<(), GuardError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(GuardError::Scheme(url.scheme().to_owned()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(GuardError::Credentials);
    }
    let literal = match url.host().ok_or(GuardError::MissingHost)? {
        Host::Domain(_) => return Ok(()),
        Host::Ipv4(address) => IpAddr::V4(address),
        Host::Ipv6(address) => IpAddr::V6(address),
    };
    if policy.allows(literal) {
        Ok(())
    } else {
        Err(GuardError::PrivateAddress(literal.to_string()))
    }
}

/// Refuses a host name with any address off limits, with a message that says why.
///
/// For the plain request [`GuardedResolver`] is what enforces the policy; a refusal there
/// only surfaces as a generic connection error, so this asks first. The browser engines
/// resolve names themselves and pick among the addresses on their own, which is why one
/// private address is enough to refuse the name. A name that does not resolve at all is
/// left to the request, which reports it.
pub async fn check_host(url: &Url, policy: AddressPolicy) -> Result<(), GuardError> {
    let Some(Host::Domain(host)) = url.host() else {
        return Ok(());
    };
    let Ok(mut resolved) = tokio::net::lookup_host((host, 0)).await else {
        return Ok(());
    };
    if resolved.all(|address| policy.allows(address.ip())) {
        Ok(())
    } else {
        Err(GuardError::PrivateAddress(host.to_owned()))
    }
}

pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [first, second, third, _] = address.octets();
    let shared_address_space = first == 100 && (second & 0xc0) == 64;
    let protocol_assignments = first == 192 && second == 0 && third == 0;
    let benchmarking = first == 198 && (second & 0xfe) == 18;
    let reserved = first >= 240;
    !(first == 0
        || address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_multicast()
        || address.is_documentation()
        || shared_address_space
        || protocol_assignments
        || benchmarking
        || reserved)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    if let Some(mapped) = address.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    let segments = address.segments();
    // Covers ::, ::1 and the deprecated IPv4-compatible form ::a.b.c.d.
    if segments[..6].iter().all(|segment| *segment == 0) {
        return false;
    }
    let nat64 = segments[0] == 0x64
        && segments[1] == 0xff9b
        && segments[2..6].iter().all(|segment| *segment == 0);
    // The IPv4-translated form ::ffff:0:a.b.c.d.
    let translated = segments[..4].iter().all(|segment| *segment == 0)
        && segments[4] == 0xffff
        && segments[5] == 0;
    if nat64 || translated {
        return is_public_v4(embedded_v4(segments[6], segments[7]));
    }
    // 6to4 carries the IPv4 address of its gateway right after the 2002 prefix.
    if segments[0] == 0x2002 {
        return is_public_v4(embedded_v4(segments[1], segments[2]));
    }
    let unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let link_local = (segments[0] & 0xffc0) == 0xfe80;
    let documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
    !(address.is_multicast() || unique_local || link_local || documentation)
}

fn embedded_v4(high: u16, low: u16) -> Ipv4Addr {
    let [high, low] = [high.to_be_bytes(), low.to_be_bytes()];
    Ipv4Addr::new(high[0], high[1], low[0], low[1])
}

/// DNS resolver that drops every address the policy refuses.
///
/// The connection is made to the addresses returned here, so a host name that
/// points at a private address cannot be reached, whatever the URL looked like.
#[derive(Debug, Clone, Copy)]
pub struct GuardedResolver {
    policy: AddressPolicy,
}

impl GuardedResolver {
    pub fn new(policy: AddressPolicy) -> Self {
        Self { policy }
    }
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = self.policy;
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let resolved = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let allowed: Vec<SocketAddr> = resolved
                .filter(|address| policy.allows(address.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(GuardError::PrivateAddress(host).into());
            }
            let addresses: Addrs = Box::new(allowed.into_iter());
            Ok(addresses)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn public(address: &str) -> bool {
        is_public(IpAddr::from_str(address).expect("test address parses"))
    }

    #[test]
    fn private_and_special_ipv4_ranges_are_not_public() {
        for address in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!public(address), "{address} must be refused");
        }
    }

    #[test]
    fn private_and_special_ipv6_ranges_are_not_public() {
        for address in [
            "::",
            "::1",
            "::10.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
            "64:ff9b::a00:1",
            "::ffff:0:127.0.0.1",
            "::ffff:0:10.0.0.1",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
            "2002:a9fe:a9fe::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
        ] {
            assert!(!public(address), "{address} must be refused");
        }
    }

    #[test]
    fn ordinary_addresses_are_public() {
        for address in [
            "1.1.1.1",
            "93.184.216.34",
            "100.128.0.1",
            "2606:4700:4700::1111",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "::ffff:0:1.1.1.1",
            "2002:101:101::1",
        ] {
            assert!(public(address), "{address} must be allowed");
        }
    }

    #[test]
    fn urls_are_checked_before_any_request() {
        let policy = AddressPolicy::PublicOnly;
        assert_eq!(
            parse_url("not a url", policy),
            Err(GuardError::Invalid("not a url".to_owned()))
        );
        assert_eq!(
            parse_url("file:///etc/passwd", policy),
            Err(GuardError::Scheme("file".to_owned()))
        );
        assert_eq!(
            parse_url("ftp://example.com/", policy),
            Err(GuardError::Scheme("ftp".to_owned()))
        );
        assert_eq!(
            parse_url("https://user:secret@example.com/", policy),
            Err(GuardError::Credentials)
        );
        assert_eq!(
            parse_url("http://127.0.0.1:8080/", policy),
            Err(GuardError::PrivateAddress("127.0.0.1".to_owned()))
        );
        assert_eq!(
            parse_url("http://[::1]/", policy),
            Err(GuardError::PrivateAddress("::1".to_owned()))
        );
        assert_eq!(
            parse_url("http://169.254.169.254/latest/", policy),
            Err(GuardError::PrivateAddress("169.254.169.254".to_owned()))
        );
        // The url crate normalises the decimal and hexadecimal spellings of an IPv4 address.
        assert_eq!(
            parse_url("http://2130706433/", policy),
            Err(GuardError::PrivateAddress("127.0.0.1".to_owned()))
        );
        assert_eq!(
            parse_url("http://0x7f.1/", policy),
            Err(GuardError::PrivateAddress("127.0.0.1".to_owned()))
        );
        assert!(parse_url(" https://example.com/page ", policy).is_ok());
    }

    #[tokio::test]
    async fn host_names_pointing_at_this_machine_do_not_resolve() {
        let resolver = GuardedResolver::new(AddressPolicy::PublicOnly);
        let name = Name::from_str("localhost").expect("valid host name");
        let error = match resolver.resolve(name).await {
            Ok(_) => panic!("localhost must not resolve under the public-only policy"),
            Err(error) => error,
        };
        assert_eq!(
            error.downcast_ref::<GuardError>(),
            Some(&GuardError::PrivateAddress("localhost".to_owned()))
        );
    }

    #[tokio::test]
    async fn the_test_policy_only_adds_loopback() {
        let resolver = GuardedResolver::new(AddressPolicy::PublicAndLoopback);
        let name = Name::from_str("localhost").expect("valid host name");
        let addresses: Vec<SocketAddr> = resolver
            .resolve(name)
            .await
            .expect("localhost resolves")
            .collect();
        assert!(addresses.iter().all(|address| address.ip().is_loopback()));
        assert!(
            !AddressPolicy::PublicAndLoopback
                .allows(IpAddr::from_str("10.0.0.1").expect("test address parses"))
        );
    }
}
