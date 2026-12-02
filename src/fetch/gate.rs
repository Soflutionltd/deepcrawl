//! The local proxy the browser engines send their traffic through.
//!
//! A browser engine resolves names, follows redirects and opens connections on its own,
//! for the page and for everything the page loads: scripts, frames, WebSockets. Asking it
//! which addresses it is about to reach leaves gaps (a name can resolve differently the
//! second time, a WebSocket is not asked about at all). So the engines are given this
//! proxy instead, on the loopback interface: every connection they make is opened here,
//! to an address the policy accepted, and every byte they receive is counted against
//! the tool call it was downloaded for.
//!
//! Only the engines of this server may use it: each page read gets a lease, whose token
//! is the user name the engine presents. Anything else on this machine is turned away.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use url::{Host, Url};

use super::EngineError;
use crate::budget::Budget;
use crate::guard::{AddressPolicy, GuardError, check_url};
use crate::proxy::Proxy;

/// The password that goes with a lease token. The token is the secret.
pub const LEASE_PASSWORD: &str = "deepcrawl";
const HEAD_LIMIT: usize = 64 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a connection may stay open without the remote side sending anything.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const CHUNK: usize = 16 * 1024;
/// Headers that speak to a proxy, not to the site: never passed on.
const HOP_HEADERS: [&str; 3] = ["proxy-authorization", "proxy-connection", "connection"];

/// Both directions of a connection, plain or encrypted.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Why a request was not relayed, as the status line the engine gets.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("400 Bad Request")]
    Malformed,
    #[error("403 Forbidden")]
    OffLimits(#[from] GuardError),
    #[error("403 Forbidden")]
    OverBudget,
    #[error("502 Bad Gateway")]
    Unreachable(String),
}

impl Refusal {
    fn reason(&self) -> String {
        match self {
            Self::Malformed => "not a proxy request".to_owned(),
            Self::OffLimits(refusal) => refusal.to_string(),
            Self::OverBudget => "this call has downloaded all it may".to_owned(),
            Self::Unreachable(reason) => reason.clone(),
        }
    }
}

/// The proxy the user named, as the gate reaches it.
struct Upstream {
    host: String,
    port: u16,
    /// Set when the proxy is spoken to over TLS.
    tls: Option<(TlsConnector, ServerName<'static>)>,
    authorization: Option<String>,
}

impl Upstream {
    fn new(proxy: &Proxy) -> Result<Self, String> {
        let server = Url::parse(&proxy.server()).map_err(|error| error.to_string())?;
        let host = server
            .host_str()
            .ok_or_else(|| "the proxy has no host".to_owned())?
            .to_owned();
        let port = server
            .port_or_known_default()
            .ok_or_else(|| "the proxy has no port".to_owned())?;
        let tls = if server.scheme() == "https" {
            let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config =
                ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()
                    .map_err(|error| error.to_string())?
                    .with_root_certificates(roots)
                    .with_no_client_auth();
            // An IPv6 address is written between brackets in a URL, and without them here.
            let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
                .map_err(|error| error.to_string())?;
            Some((TlsConnector::from(Arc::new(config)), name))
        } else {
            None
        };
        let authorization = proxy
            .credentials()
            .map(|(username, password)| basic(username, password));
        Ok(Self {
            host,
            port,
            tls,
            authorization,
        })
    }
}

fn basic(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    )
}

struct Shared {
    policy: AddressPolicy,
    upstream: Option<Upstream>,
    /// The budget of each page being read, by the authorization its engine presents.
    leases: Mutex<HashMap<String, Budget>>,
}

impl Shared {
    fn leases(&self) -> std::sync::MutexGuard<'_, HashMap<String, Budget>> {
        // A map of budgets stays usable whatever happened to the task that held it.
        self.leases.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The right of one page read to use the gate. Dropped, its token opens nothing.
pub struct Lease {
    server: String,
    token: String,
    shared: Arc<Shared>,
}

impl Lease {
    /// `http://127.0.0.1:port`, without the token.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// The user name the engine presents; the password is [`LEASE_PASSWORD`].
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The gate as one URL, token included, for the engines that take it in one piece.
    pub fn url_with_token(&self) -> String {
        self.server.replacen(
            "http://",
            &format!("http://{}:{LEASE_PASSWORD}@", self.token),
            1,
        )
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.shared
            .leases()
            .remove(&basic(&self.token, LEASE_PASSWORD));
    }
}

struct Listening {
    address: SocketAddr,
    shared: Arc<Shared>,
    accepting: JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// The gate of this server, opened the first time an engine needs it.
pub struct Gate {
    policy: AddressPolicy,
    upstream: Option<Proxy>,
    listening: OnceCell<Listening>,
}

/// Says what the gate is, never the tokens it knows.
impl std::fmt::Debug for Gate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Gate")
            .field("policy", &self.policy)
            .field("upstream", &self.upstream)
            .field("open", &self.listening.initialized())
            .finish()
    }
}

impl Gate {
    pub fn new(policy: AddressPolicy, upstream: Option<Proxy>) -> Self {
        Self {
            policy,
            upstream,
            listening: OnceCell::new(),
        }
    }

    /// Lets one page read through, its downloads counted against `budget`.
    pub async fn lease(&self, budget: Budget) -> Result<Lease, EngineError> {
        let unavailable =
            |reason: String| EngineError::Unavailable(format!("the local proxy: {reason}"));
        let listening = self
            .listening
            .get_or_try_init(|| open(self.policy, self.upstream.as_ref()))
            .await
            .map_err(unavailable)?;
        let mut random = [0u8; 16];
        aws_lc_rs::default_provider()
            .secure_random
            .fill(&mut random)
            .map_err(|_| unavailable("no random token could be drawn".to_owned()))?;
        let token = hex::encode(random);
        listening
            .shared
            .leases()
            .insert(basic(&token, LEASE_PASSWORD), budget);
        Ok(Lease {
            server: format!("http://{}", listening.address),
            token,
            shared: Arc::clone(&listening.shared),
        })
    }
}

async fn open(policy: AddressPolicy, upstream: Option<&Proxy>) -> Result<Listening, String> {
    let shared = Arc::new(Shared {
        policy,
        upstream: upstream.map(Upstream::new).transpose()?,
        leases: Mutex::new(HashMap::new()),
    });
    let listener = TcpListener::bind((IpAddr::from([127, 0, 0, 1]), 0))
        .await
        .map_err(|error| error.to_string())?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let accepted = Arc::clone(&shared);
    let accepting = tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(serve(client, Arc::clone(&accepted)));
        }
    });
    Ok(Listening {
        address,
        shared,
        accepting,
    })
}

/// The head of a request, and whatever arrived behind it.
struct Request {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    rest: Vec<u8>,
}

impl Request {
    async fn read(client: &mut TcpStream) -> Option<Self> {
        let (head, rest) = read_head(client).await?;
        let text = String::from_utf8_lossy(&head);
        let mut lines = text.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, target, version) = (first.next()?, first.next()?, first.next()?);
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect();
        Some(Self {
            method: method.to_owned(),
            target: target.to_owned(),
            version: version.to_owned(),
            headers,
            rest,
        })
    }

    fn header(&self, wanted: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value.as_str())
    }

    /// Where the request goes: the authority of a CONNECT, the absolute URL otherwise.
    fn destination(&self, policy: AddressPolicy) -> Result<Url, Refusal> {
        let raw = if self.method == "CONNECT" {
            // A host and a port, nothing else: what is checked here must be all a proxy
            // further on could read in the target.
            if self.target.contains(['/', '\\', '?', '#', '@']) {
                return Err(Refusal::Malformed);
            }
            format!("https://{}/", self.target)
        } else {
            self.target.clone()
        };
        let url = Url::parse(&raw).map_err(|_| Refusal::Malformed)?;
        check_url(&url, policy)?;
        Ok(url)
    }

    /// How many bytes of body follow the head of a request that is not a tunnel.
    fn body_length(&self) -> Result<u64, Refusal> {
        // A body without a stated length cannot be told from a second request.
        if self.header("transfer-encoding").is_some() {
            return Err(Refusal::Malformed);
        }
        match self.header("content-length") {
            Some(length) => length.parse().map_err(|_| Refusal::Malformed),
            None => Ok(0),
        }
    }

    /// The head as it is sent on: with the path alone for the site itself, with the whole
    /// address for a proxy, and one request per connection either way.
    fn forwarded(&self, url: &Url, upstream: Option<&Upstream>) -> Vec<u8> {
        let target = match upstream {
            Some(_) => url.as_str().to_owned(),
            None => match url.query() {
                Some(query) => format!("{}?{query}", url.path()),
                None => url.path().to_owned(),
            },
        };
        let mut head = format!("{} {target} {}\r\n", self.method, self.version);
        for (name, value) in &self.headers {
            if !HOP_HEADERS.iter().any(|hop| name.eq_ignore_ascii_case(hop)) {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
        }
        if let Some(authorization) = upstream.and_then(|proxy| proxy.authorization.as_ref()) {
            head.push_str(&format!("Proxy-Authorization: {authorization}\r\n"));
        }
        head.push_str("Connection: close\r\n\r\n");
        head.into_bytes()
    }
}

/// Reads up to the blank line that ends a head. `None` when it never comes.
async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut received = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
            let rest = received.split_off(end + 4);
            received.truncate(end);
            return Some((received, rest));
        }
        if received.len() > HEAD_LIMIT {
            return None;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => received.extend_from_slice(&chunk[..read]),
        }
    }
}

async fn serve(mut client: TcpStream, shared: Arc<Shared>) {
    let Ok(Some(request)) = tokio::time::timeout(HEAD_TIMEOUT, Request::read(&mut client)).await
    else {
        return;
    };
    let budget = request
        .header("proxy-authorization")
        .and_then(|presented| shared.leases().get(presented).cloned());
    let Some(budget) = budget else {
        answer(
            &mut client,
            "407 Proxy Authentication Required",
            "Proxy-Authenticate: Basic realm=\"deepcrawl\"\r\n",
            "this proxy only serves the deepcrawl server that opened it",
        )
        .await;
        return;
    };
    if let Err(refusal) = relay(&mut client, &request, &shared, &budget).await {
        answer(&mut client, &refusal.to_string(), "", &refusal.reason()).await;
    }
}

async fn answer(client: &mut TcpStream, status: &str, header: &str, reason: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{header}\r\n{reason}",
        reason.len()
    );
    // The engine may have hung up already: there is then nobody left to tell.
    let _sent = client.write_all(reply.as_bytes()).await;
    let _closed = client.shutdown().await;
}

async fn relay(
    client: &mut TcpStream,
    request: &Request,
    shared: &Shared,
    budget: &Budget,
) -> Result<(), Refusal> {
    if budget.exhausted() {
        return Err(Refusal::OverBudget);
    }
    let url = request.destination(shared.policy)?;
    let unreachable = |error: std::io::Error| Refusal::Unreachable(error.to_string());
    let upstream = shared.upstream.as_ref();
    let mut remote = match upstream {
        Some(proxy) => through(proxy, shared.policy).await?,
        None => Box::new(connect(&url, shared.policy).await?),
    };
    if request.method == "CONNECT" {
        let mut early = Vec::new();
        if let Some(proxy) = upstream {
            early = ask_for_tunnel(&mut remote, &authority(&url)?, proxy).await?;
        }
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(unreachable)?;
        remote.write_all(&request.rest).await.map_err(unreachable)?;
        if budget.spend(early.len() as u64).is_ok() {
            client.write_all(&early).await.map_err(unreachable)?;
            tunnel(client, remote, budget, u64::MAX).await;
        }
    } else {
        // One request and its body, no more: a second request written behind the first
        // would reach the site, or the proxy, without having been checked.
        let body = request.body_length()?;
        let arrived = request
            .rest
            .len()
            .min(usize::try_from(body).unwrap_or(usize::MAX));
        remote
            .write_all(&request.forwarded(&url, upstream))
            .await
            .map_err(unreachable)?;
        remote
            .write_all(&request.rest[..arrived])
            .await
            .map_err(unreachable)?;
        tunnel(client, remote, budget, body - arrived as u64).await;
    }
    Ok(())
}

/// `host:port` as the gate read it, for the proxy that is asked for the tunnel.
fn authority(url: &Url) -> Result<String, Refusal> {
    let host = url.host_str().ok_or(GuardError::MissingHost)?;
    let port = url.port_or_known_default().ok_or(Refusal::Malformed)?;
    Ok(format!("{host}:{port}"))
}

/// Opens a connection to the host of the URL, on an address the policy accepts: the
/// address that was checked is the address connected to.
async fn connect(url: &Url, policy: AddressPolicy) -> Result<TcpStream, Refusal> {
    let port = url.port_or_known_default().ok_or(Refusal::Malformed)?;
    let candidates: Vec<SocketAddr> = match url.host().ok_or(GuardError::MissingHost)? {
        Host::Ipv4(address) => vec![SocketAddr::new(IpAddr::V4(address), port)],
        Host::Ipv6(address) => vec![SocketAddr::new(IpAddr::V6(address), port)],
        Host::Domain(name) => tokio::net::lookup_host((name, port))
            .await
            .map_err(|error| Refusal::Unreachable(format!("{name}: {error}")))?
            .collect(),
    };
    let host = url.host_str().unwrap_or_default();
    let mut failure = Refusal::OffLimits(GuardError::PrivateAddress(host.to_owned()));
    for address in candidates
        .into_iter()
        .filter(|address| policy.allows(address.ip()))
    {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(error)) => failure = Refusal::Unreachable(format!("{host}: {error}")),
            Err(_) => failure = Refusal::Unreachable(format!("{host}: no answer")),
        }
    }
    Err(failure)
}

/// Opens the connection to the proxy the user named, encrypted when it asks for it.
async fn through(proxy: &Upstream, policy: AddressPolicy) -> Result<Box<dyn Stream>, Refusal> {
    let address = Url::parse(&format!("http://{}:{}/", proxy.host, proxy.port))
        .map_err(|_| Refusal::Malformed)?;
    let stream = connect(&address, policy).await?;
    match &proxy.tls {
        Some((connector, name)) => {
            let encrypted =
                tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(name.clone(), stream))
                    .await
                    .map_err(|_| Refusal::Unreachable("the proxy: no answer".to_owned()))?
                    .map_err(|error| Refusal::Unreachable(format!("the proxy: {error}")))?;
            Ok(Box::new(encrypted))
        }
        None => Ok(Box::new(stream)),
    }
}

/// Asks the proxy for a tunnel to the target. Returns what it sent after its agreement.
async fn ask_for_tunnel(
    remote: &mut Box<dyn Stream>,
    target: &str,
    proxy: &Upstream,
) -> Result<Vec<u8>, Refusal> {
    let mut ask = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(authorization) = &proxy.authorization {
        ask.push_str(&format!("Proxy-Authorization: {authorization}\r\n"));
    }
    ask.push_str("\r\n");
    remote
        .write_all(ask.as_bytes())
        .await
        .map_err(|error| Refusal::Unreachable(format!("the proxy: {error}")))?;
    let silent = || Refusal::Unreachable("the proxy gave no answer".to_owned());
    let (head, rest) = tokio::time::timeout(HEAD_TIMEOUT, read_head(remote))
        .await
        .map_err(|_| silent())?
        .ok_or_else(silent)?;
    let status_line = String::from_utf8_lossy(&head)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    if status_line.split(' ').nth(1) == Some("200") {
        Ok(rest)
    } else {
        Err(Refusal::Unreachable(format!(
            "the proxy answered \"{status_line}\""
        )))
    }
}

/// Carries bytes both ways, `upload_limit` at most from the engine, until the remote
/// side is done, stays silent for too long, or the call is over its budget.
async fn tunnel(
    client: &mut TcpStream,
    remote: Box<dyn Stream>,
    budget: &Budget,
    upload_limit: u64,
) {
    let (from_client, mut to_client) = client.split();
    let (mut from_remote, mut to_remote) = tokio::io::split(remote);
    let upload = async {
        // Either side hanging up ends the exchange; neither is an error to report.
        let _copied = tokio::io::copy(&mut from_client.take(upload_limit), &mut to_remote).await;
        let _closed = to_remote.shutdown().await;
    };
    let download = async {
        let mut chunk = vec![0u8; CHUNK];
        loop {
            // A site that keeps a connection open and says nothing is not waited for forever.
            let read = match tokio::time::timeout(IDLE_TIMEOUT, from_remote.read(&mut chunk)).await
            {
                Ok(Ok(0) | Err(_)) | Err(_) => break,
                Ok(Ok(read)) => read,
            };
            if budget.spend(read as u64).is_err()
                || to_client.write_all(&chunk[..read]).await.is_err()
            {
                break;
            }
        }
        let _closed = to_client.shutdown().await;
    };
    tokio::pin!(upload, download);
    let mut uploading = true;
    loop {
        tokio::select! {
            () = &mut upload, if uploading => uploading = false,
            () = &mut download => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Limits;
    use crate::fetch::http::test_server;

    async fn exchange(gate: &str, request: String) -> String {
        let mut stream = TcpStream::connect(gate.trim_start_matches("http://"))
            .await
            .expect("the gate listens");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("the request is sent");
        let mut reply = Vec::new();
        // The gate closes the connection once the answer is whole.
        let _read = stream.read_to_end(&mut reply).await;
        String::from_utf8_lossy(&reply).into_owned()
    }

    fn get(address: &str, lease: Option<&Lease>) -> String {
        let authorization = lease
            .map(|lease| {
                format!(
                    "Proxy-Authorization: {}\r\n",
                    basic(lease.token(), LEASE_PASSWORD)
                )
            })
            .unwrap_or_default();
        format!(
            "GET {address} HTTP/1.1\r\nHost: test\r\n{authorization}Proxy-Connection: keep-alive\r\n\r\n"
        )
    }

    fn roomy() -> Budget {
        Budget::new(Limits::default())
    }

    #[tokio::test]
    async fn a_page_is_relayed_for_the_engine_that_holds_a_lease() {
        let origin = test_server::spawn().await;
        let gate = Gate::new(AddressPolicy::PublicAndLoopback, None);
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        let reply = exchange(lease.server(), get(&format!("{origin}/"), Some(&lease))).await;
        assert!(reply.starts_with("HTTP/1.1 200"), "got {reply}");
        assert!(reply.contains("Hello from the test server."), "got {reply}");
        assert!(
            lease
                .url_with_token()
                .contains(&format!("{}:{LEASE_PASSWORD}@127.0.0.1", lease.token())),
            "got {}",
            lease.url_with_token()
        );
    }

    #[tokio::test]
    async fn nothing_is_relayed_without_a_lease_or_after_it_ended() {
        let origin = test_server::spawn().await;
        let gate = Gate::new(AddressPolicy::PublicAndLoopback, None);
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        let server = lease.server().to_owned();
        let page = format!("{origin}/");

        let anonymous = exchange(&server, get(&page, None)).await;
        assert!(anonymous.starts_with("HTTP/1.1 407"), "got {anonymous}");

        let ended = get(&page, Some(&lease));
        drop(lease);
        let late = exchange(&server, ended).await;
        assert!(late.starts_with("HTTP/1.1 407"), "got {late}");
    }

    #[tokio::test]
    async fn private_addresses_are_refused_by_name_by_literal_and_through_a_tunnel() {
        let origin = test_server::spawn().await;
        let gate = Gate::new(AddressPolicy::PublicOnly, None);
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        let port = origin.rsplit(':').next().expect("the origin has a port");
        for request in [
            get(&format!("{origin}/"), Some(&lease)),
            get(&format!("http://localhost:{port}/"), Some(&lease)),
            get("http://10.0.0.1/", Some(&lease)),
            get("http://[::ffff:127.0.0.1]/", Some(&lease)),
            get("file:///etc/passwd", Some(&lease)),
            get(
                &format!("http://user:secret@127.0.0.1:{port}/"),
                Some(&lease),
            ),
            format!(
                "CONNECT 127.0.0.1:{port} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n",
                basic(lease.token(), LEASE_PASSWORD)
            ),
            format!(
                "CONNECT localhost:{port} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n",
                basic(lease.token(), LEASE_PASSWORD)
            ),
        ] {
            let reply = exchange(lease.server(), request.clone()).await;
            assert!(reply.starts_with("HTTP/1.1 403"), "{request} got {reply}");
        }
    }

    #[tokio::test]
    async fn a_tunnel_target_is_a_host_and_a_port_and_nothing_else() {
        let policy = AddressPolicy::PublicAndLoopback;
        let proxy_address = test_server::spawn_proxy().await;
        let proxy = Proxy::parse(&format!("http://buyer:s3cret@{proxy_address}"), policy)
            .await
            .expect("the tests may use a local proxy");
        let gate = Gate::new(policy, Some(proxy));
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        for target in [
            "example.com/@10.0.0.1:80",
            "example.com#@10.0.0.1:80",
            "example.com?@10.0.0.1:80",
            "example.com\\@10.0.0.1:80",
            "user@example.com:443",
        ] {
            let reply = exchange(
                lease.server(),
                format!(
                    "CONNECT {target} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n",
                    basic(lease.token(), LEASE_PASSWORD)
                ),
            )
            .await;
            assert!(reply.starts_with("HTTP/1.1 400"), "{target} got {reply}");
        }
    }

    #[tokio::test]
    async fn a_second_request_behind_the_first_is_not_sent_on() {
        let origin = test_server::spawn().await;
        let gate = Gate::new(AddressPolicy::PublicAndLoopback, None);
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        let authorization = basic(lease.token(), LEASE_PASSWORD);
        let reply = exchange(
            lease.server(),
            format!(
                "GET {origin}/ HTTP/1.1\r\nHost: test\r\nProxy-Authorization: {authorization}\r\n\r\nGET {origin}/site/ HTTP/1.1\r\nHost: test\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(reply.matches("HTTP/1.1 200").count(), 1, "got {reply}");

        let chunked = exchange(
            lease.server(),
            format!(
                "POST {origin}/ HTTP/1.1\r\nHost: test\r\nProxy-Authorization: {authorization}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
            ),
        )
        .await;
        assert!(chunked.starts_with("HTTP/1.1 400"), "got {chunked}");
    }

    #[tokio::test]
    async fn a_tunnel_carries_bytes_both_ways() {
        let origin = test_server::spawn().await;
        let gate = Gate::new(AddressPolicy::PublicAndLoopback, None);
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        let authority = origin.trim_start_matches("http://");
        let reply = exchange(
            lease.server(),
            format!(
                "CONNECT {authority} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\nGET / HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n",
                basic(lease.token(), LEASE_PASSWORD)
            ),
        )
        .await;
        assert!(
            reply.starts_with("HTTP/1.1 200 Connection Established"),
            "got {reply}"
        );
        assert!(reply.contains("Hello from the test server."), "got {reply}");
    }

    #[tokio::test]
    async fn a_download_stops_once_the_call_is_over_its_budget() {
        let origin = test_server::spawn().await;
        let gate = Gate::new(AddressPolicy::PublicAndLoopback, None);
        let budget = Budget::new(Limits {
            response: 40,
            total: 40,
        });
        let lease = gate.lease(budget.clone()).await.expect("the gate opens");
        let page = get(&format!("{origin}/"), Some(&lease));

        let cut = exchange(lease.server(), page.clone()).await;
        assert!(!cut.contains("Hello from the test server."), "got {cut}");
        assert!(budget.exhausted());

        let refused = exchange(lease.server(), page).await;
        assert!(refused.starts_with("HTTP/1.1 403"), "got {refused}");
    }

    #[tokio::test]
    async fn the_proxy_of_the_user_is_asked_with_its_own_credentials() {
        let policy = AddressPolicy::PublicAndLoopback;
        let proxy_address = test_server::spawn_proxy().await;
        let proxy = Proxy::parse(&format!("http://buyer:s3cret@{proxy_address}"), policy)
            .await
            .expect("the tests may use a local proxy");
        let gate = Gate::new(policy, Some(proxy));
        let lease = gate.lease(roomy()).await.expect("the gate opens");
        // A name that resolves nowhere: only the proxy can have answered for it.
        let reply = exchange(
            lease.server(),
            get("http://shop.invalid/keyboards", Some(&lease)),
        )
        .await;
        assert!(
            reply.contains("Through the proxy: http://shop.invalid/keyboards"),
            "got {reply}"
        );
    }
}
