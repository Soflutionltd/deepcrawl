//! Plain HTTP fetch: one request, no JavaScript.

use std::sync::Arc;
use std::time::Duration;

use spider::page::validate_empty;
use spider::reqwest::StatusCode;
use spider::reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue};
use spider::reqwest::redirect::Policy;
use spider::{Client, ClientBuilder};
use url::Url;

use super::{Engine, EngineError, FetchedPage};
use crate::budget::{Budget, BudgetError};
use crate::guard::{AddressPolicy, GuardError, GuardedResolver, check_host, check_url};
use crate::office::{self, MAX_OFFICE_BYTES};
use crate::pdf::{MAX_PDF_BYTES, looks_like_pdf};
use crate::proxy::Proxy;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REDIRECTS: usize = 5;
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";

#[derive(Debug, thiserror::Error)]
#[error("the HTTP client could not be built: {0}")]
pub struct ClientError(String);

/// What one request brought back.
#[derive(Debug, Clone)]
pub enum Fetched {
    Page(FetchedPage),
    /// A PDF document, as the bytes the server sent.
    Pdf {
        bytes: Vec<u8>,
        final_url: Url,
    },
    /// A Word, Excel or PowerPoint document, as the bytes the server sent.
    Office {
        bytes: Vec<u8>,
        final_url: Url,
    },
}

/// What the server sent, read no further than the limit of its kind.
struct Answer {
    status: StatusCode,
    final_url: Url,
    bytes: Vec<u8>,
}

impl Answer {
    /// The bytes of a file that was served; an error for a refusal or for nothing at all.
    fn into_file(self) -> Result<Vec<u8>, EngineError> {
        if !self.status.is_success() {
            return Err(EngineError::Status(self.status.as_u16()));
        }
        if self.bytes.is_empty() {
            return Err(EngineError::Empty);
        }
        Ok(self.bytes)
    }
}

#[derive(Debug, Clone)]
pub struct HttpFetcher {
    client: Client,
    policy: AddressPolicy,
    /// True when requests go through a proxy, which then resolves the host names.
    proxied: bool,
}

impl HttpFetcher {
    #[cfg(test)]
    pub fn new(policy: AddressPolicy) -> Result<Self, ClientError> {
        Self::with_proxy(policy, None)
    }

    pub fn with_proxy(policy: AddressPolicy, proxy: Option<&Proxy>) -> Result<Self, ClientError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            ),
        );
        headers.insert(
            ACCEPT_LANGUAGE,
            HeaderValue::from_static("en-US,en;q=0.9,fr;q=0.8"),
        );

        let redirects = Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error(format!("more than {MAX_REDIRECTS} redirects"));
            }
            match check_url(attempt.url(), policy) {
                Ok(()) => attempt.follow(),
                Err(refusal) => attempt.error(refusal),
            }
        });

        let builder = ClientBuilder::new()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirects)
            // With a proxy, this resolves the proxy's own name, and keeps refusing it
            // should that name ever point at a private address.
            .dns_resolver(Arc::new(GuardedResolver::new(policy)));
        let builder = match proxy {
            Some(proxy) => builder.proxy(
                spider::reqwest::Proxy::all(proxy.url_with_credentials())
                    // The reason is not repeated: it may quote the URL and its password.
                    .map_err(|_| {
                        ClientError("the proxy was refused by the HTTP client".to_owned())
                    })?,
            ),
            // A proxy found in the system settings would resolve host names itself and
            // bypass the resolver above: only the one the user named here is used.
            None => builder.no_proxy(),
        };
        let client = builder
            .build()
            .map_err(|error| ClientError(error.to_string()))?;

        Ok(Self {
            client,
            policy,
            proxied: proxy.is_some(),
        })
    }

    /// Fetches a page. A document at that address is an error here: see [`HttpFetcher::fetch_any`].
    #[cfg(test)]
    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, EngineError> {
        match self.fetch_any(url).await? {
            Fetched::Page(page) => Ok(page),
            Fetched::Pdf { .. } => Err(EngineError::Failed(
                "a PDF document, not a web page".to_owned(),
            )),
            Fetched::Office { .. } => Err(EngineError::Failed(
                "an office document, not a web page".to_owned(),
            )),
        }
    }

    /// Fetches what is at the address: a page, or the PDF or office document served there.
    pub async fn fetch_any(&self, url: &Url) -> Result<Fetched, EngineError> {
        let page_limit = Budget::current().response_limit();
        // A document is allowed more than a page: which one this is shows in its first bytes.
        let answer = self
            .get(url, |start| {
                if looks_like_pdf(start) {
                    page_limit.max(MAX_PDF_BYTES as u64)
                } else if office::may_be_office(start) {
                    page_limit.max(MAX_OFFICE_BYTES as u64)
                } else {
                    page_limit
                }
            })
            .await?;
        // Without a proxy the resolver saw every name on the way. Behind one it saw none:
        // where the redirects ended is at least checked against what this machine resolves.
        if self.proxied {
            check_host(&answer.final_url, self.policy).await?;
        }
        if answer.status.is_success() && looks_like_pdf(&answer.bytes) {
            return Ok(Fetched::Pdf {
                bytes: answer.bytes,
                final_url: answer.final_url,
            });
        }
        if answer.status.is_success() && office::kind_of(&answer.bytes).is_some() {
            return Ok(Fetched::Office {
                bytes: answer.bytes,
                final_url: answer.final_url,
            });
        }
        if !answer.status.is_success() {
            return Err(EngineError::Status(answer.status.as_u16()));
        }
        let html = match String::from_utf8(answer.bytes) {
            Ok(text) => text,
            Err(other_encoding) => {
                spider::auto_encoder::auto_encode_bytes(other_encoding.as_bytes())
            }
        };
        if is_blank(&html) {
            return Err(EngineError::Empty);
        }

        Ok(Fetched::Page(FetchedPage {
            html,
            final_url: answer.final_url,
            engine: Engine::Http,
        }))
    }

    /// Fetches a document that is not a page (robots.txt, a sitemap) as the bytes the
    /// server sent, with the address its redirects ended at.
    pub async fn fetch_raw(&self, url: &Url) -> Result<(Vec<u8>, Url), EngineError> {
        let answer = self
            .get(url, |_| Budget::current().response_limit())
            .await?;
        let final_url = answer.final_url.clone();
        Ok((answer.into_file()?, final_url))
    }

    /// Fetches a file as the bytes the server sent, `limit` bytes at most.
    pub async fn fetch_file(&self, url: &Url, limit: u64) -> Result<Vec<u8>, EngineError> {
        self.get(url, |_| limit).await?.into_file()
    }

    /// One request, its body read as it arrives and dropped once it passes the limit
    /// `limit_of` gives for what was read so far. Every byte counts against the tool call.
    async fn get(&self, url: &Url, limit_of: impl Fn(&[u8]) -> u64) -> Result<Answer, EngineError> {
        // A literal address never goes through the resolver, so it is checked here.
        check_url(url, self.policy)?;
        let budget = Budget::current();
        budget.spend(0)?;
        let mut response = self
            .client
            .get(url.as_str())
            .send()
            .await
            .map_err(request_failed)?;
        let status = response.status();
        let final_url = Url::parse(response.url().as_str())
            .map_err(|_| GuardError::Invalid(response.url().to_string()))?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_failed)? {
            budget.spend(chunk.len() as u64)?;
            bytes.extend_from_slice(&chunk);
            let limit = limit_of(&bytes);
            if bytes.len() as u64 > limit {
                return Err(BudgetError::Response(limit).into());
            }
        }
        Ok(Answer {
            status,
            final_url,
            bytes,
        })
    }
}

/// Why a request brought nothing back, with the cause the HTTP client keeps under its own message.
fn request_failed(error: spider::reqwest::Error) -> EngineError {
    if error.is_timeout() {
        return EngineError::Timeout(REQUEST_TIMEOUT.as_secs());
    }
    let mut reason = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(deeper) = cause {
        reason = format!("{reason}: {deeper}");
        cause = deeper.source();
    }
    EngineError::Failed(reason)
}

/// No text at all, or one of the empty documents spider knows servers and anti-bot layers send.
fn is_blank(html: &str) -> bool {
    html.trim().is_empty() || !validate_empty(&Some(html.as_bytes().to_vec()), true)
}

#[cfg(test)]
pub(crate) mod test_server {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    pub const PAGE: &str = "<html><head><title>Local page</title></head><body><p>Hello from the test server.</p></body></html>";
    /// A page whose content only appears once it is clicked and typed into.
    const INTERACTIVE_PAGE: &str = r#"<html><head><title>Interactive</title></head><body>
        <h1>Interactive page</h1>
        <button id="more" onclick="document.getElementById('slot').innerHTML = '<p id=details>Shown after the click.</p>'">Show more</button>
        <div id="slot"></div>
        <input id="search" type="text" onkeydown="if (event.key === 'Enter') document.getElementById('found').textContent = 'Searched: ' + this.value">
        <p id="found"></p>
        <input id="password" type="password">
        <input id="card" type="text" autocomplete="cc-number">
        <input id="code" type="text" autocomplete="one-time-code">
        <label id="label" for="password">Password</label>
        <div id="wrapper" onclick="document.getElementById('password').focus()">Sign in here</div>
        <input id="plain" type="text" name="user_password">
        <input id="trap" type="text" onfocus="document.getElementById('password').focus()">
        <p id="prose">Nothing to type in here.</p>
        <input id="travellers" type="text" name="passengers" placeholder="Business name" onkeydown="if (event.key === 'Enter') document.getElementById('found').textContent = 'Travellers: ' + this.value">
        <input id="camel" type="text" name="newUserPass">
        <input id="number" type="text" name="ccNumber">
        <button id="ask" onclick="alert('Are you there?'); document.getElementById('slot').innerHTML = '<p id=after>After the dialog.</p>'">Ask</button>
        <a id="popup" href="/final" target="_blank">Open beside</a>
        <div style="height: 3000px"></div><p>Bottom of the page.</p>
        </body></html>"#;
    /// Not valid text: a file must come out of a clone byte for byte.
    pub const LOGO_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe\xfd\x00";

    fn response(status: &str, extra_header: &str, body: &str) -> Vec<u8> {
        typed_response(
            status,
            "text/html; charset=utf-8",
            extra_header,
            body.as_bytes(),
        )
    }

    fn typed_response(
        status: &str,
        content_type: &str,
        extra_header: &str,
        body: &[u8],
    ) -> Vec<u8> {
        let mut reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_header}\r\n",
            body.len()
        )
        .into_bytes();
        reply.extend_from_slice(body);
        reply
    }

    /// A page long enough to be taken as the content by the first engine.
    fn site_page(title: &str, links: &[&str]) -> Vec<u8> {
        let anchors: String = links
            .iter()
            .map(|link| format!("<li><a href=\"{link}\">Go to {link}</a></li>"))
            .collect();
        let paragraph = format!("This is the page called {title}, served by the test server. ");
        response(
            "200 OK",
            "",
            &format!(
                "<html><head><title>{title}</title></head><body><h1>{title}</h1><p>{}</p><ul>{anchors}</ul></body></html>",
                paragraph.repeat(12)
            ),
        )
    }

    fn gzip(text: &str) -> Vec<u8> {
        use std::io::Write;

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(text.as_bytes())
            .expect("writing to memory succeeds");
        encoder.finish().expect("the stream closes")
    }

    /// A proxy that asks for `buyer` / `s3cret` and answers every address itself,
    /// naming the address it was asked for. Returns its own address.
    pub async fn spawn_proxy() -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a local port is free");
        let address = listener.local_addr().expect("the listener has an address");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request);
                    let target = text.split_whitespace().nth(1).unwrap_or_default();
                    let authorized = text.lines().filter_map(|line| line.split_once(':')).any(
                        |(name, value)| {
                            name.eq_ignore_ascii_case("proxy-authorization")
                                && value.trim() == "Basic YnV5ZXI6czNjcmV0"
                        },
                    );
                    let reply = if authorized {
                        response(
                            "200 OK",
                            "",
                            &format!(
                                "<html><body><p>Through the proxy: {target}</p></body></html>"
                            ),
                        )
                    } else {
                        response(
                            "407 Proxy Authentication Required",
                            "Proxy-Authenticate: Basic realm=\"test\"\r\n",
                            "<html><body>Proxy authentication required</body></html>",
                        )
                    };
                    // The client may hang up first; the test asserts on what it received.
                    let _sent = stream.write_all(&reply).await;
                });
            }
        });
        format!("{address}")
    }

    /// The small site under `/site/`, with its robots.txt and its sitemaps.
    fn site_route(origin: &str, path: &str) -> Option<Vec<u8>> {
        Some(match path {
            "/robots.txt" => typed_response(
                "200 OK",
                "text/plain",
                "",
                format!(
                    "User-agent: *\nDisallow: /site/private/\n\nSitemap: {origin}/maps/index.xml\n"
                )
                .as_bytes(),
            ),
            "/maps/index.xml" => typed_response(
                "200 OK",
                "application/xml",
                "",
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\"><sitemap><loc>{origin}/maps/pages.xml.gz</loc></sitemap></sitemapindex>"
                )
                .as_bytes(),
            ),
            "/maps/pages.xml.gz" => typed_response(
                "200 OK",
                "application/gzip",
                "",
                &gzip(&format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\"><url><loc>{origin}/site/</loc></url><url><loc>{origin}/site/a</loc></url><url><loc>{origin}/site/listed?x=1&amp;y=2</loc></url><url><loc>https://elsewhere.example/page</loc></url></urlset>"
                )),
            ),
            "/site/" => site_page(
                "Site home",
                &[
                    "/site/a",
                    "/site/b",
                    "/site/private/secret",
                    "/site/manual.pdf",
                    "https://elsewhere.example/",
                    "#top",
                ],
            ),
            "/site/a" => site_page("Page A", &["/site/c", "/site/"]),
            "/site/b" => site_page("Page B", &["/site/a#details", "/site/gone"]),
            "/site/c" => site_page("Page C", &["/site/away"]),
            // The same server under another host name: for a crawl, another site.
            "/site/away" => response(
                "302 Found",
                &format!(
                    "Location: {}/site/private/secret\r\n",
                    origin.replace("127.0.0.1", "localhost")
                ),
                "",
            ),
            "/site/private/secret" => site_page("Secret", &[]),
            // Links that are allowed themselves and redirect, on the same site, to a page
            // robots.txt disallows and to a page a pattern may leave out.
            "/hop/" => site_page("Hop home", &["/hop/door", "/hop/side", "/hop/plain"]),
            "/hop/door" => response(
                "302 Found",
                &format!("Location: {origin}/site/private/secret\r\n"),
                "",
            ),
            "/hop/side" => response(
                "302 Found",
                &format!("Location: {origin}/hop/drafts/one\r\n"),
                "",
            ),
            "/hop/drafts/one" => site_page("Draft one", &["/hop/drafts/two"]),
            "/hop/drafts/two" => site_page("Draft two", &[]),
            "/hop/plain" => site_page("Plain", &[]),
            // A page with a stylesheet that needs two more files, an image, and a missing image.
            "/clone/" => response(
                "200 OK",
                "",
                "<html><head><title>Clone me</title><link rel=\"stylesheet\" href=\"site.css\"></head><body><h1>Clone me</h1><p>A page with its own files.</p><img src=\"logo.png\" alt=\"Logo\"><img src=\"missing.png\" alt=\"Gone\"></body></html>",
            ),
            "/clone/site.css" => typed_response(
                "200 OK",
                "text/css",
                "",
                b"@import \"more.css\";\n@font-face { font-family: A; src: url(fonts/a.woff2) }\nh1 { font-family: A }\n",
            ),
            "/clone/more.css" => typed_response("200 OK", "text/css", "", b"p { color: #333 }\n"),
            "/clone/fonts/a.woff2" => typed_response("200 OK", "font/woff2", "", b"wOF2\x00\x01\xff\xfe"),
            "/clone/logo.png" => typed_response("200 OK", "image/png", "", LOGO_BYTES),
            // Served without the extension and under a wrong type: only its bytes say what it is.
            "/minutes" => typed_response(
                "200 OK",
                "application/octet-stream",
                "",
                &crate::office::tests::sample_docx("<w:p><w:r><w:t>Minutes</w:t></w:r></w:p>"),
            ),
            "/report" => typed_response(
                "200 OK",
                "application/octet-stream",
                "",
                &crate::pdf::tests::sample_pdf("Quarterly report"),
            ),
            _ => return None,
        })
    }

    /// Serves a handful of fixed routes on the loopback interface and returns its origin.
    pub async fn spawn() -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port is free");
        let origin = format!(
            "http://{}",
            listener.local_addr().expect("the listener has an address")
        );
        let served_origin = origin.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let origin = served_origin.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request);
                    let path = text.split_whitespace().nth(1).unwrap_or("/");
                    let reply = match path {
                        "/" | "/final" => response("200 OK", "", PAGE),
                        "/redirect" => response("302 Found", "Location: /final\r\n", ""),
                        "/to-private" => {
                            response("302 Found", "Location: http://10.0.0.1/\r\n", "")
                        }
                        "/blank" => response("200 OK", "", ""),
                        "/interactive" => response("200 OK", "", INTERACTIVE_PAGE),
                        "/shell" => {
                            response("200 OK", "", "<html><head></head><body></body></html>")
                        }
                        other => site_route(&origin, other).unwrap_or_else(|| {
                            response("404 Not Found", "", "<html><body>missing</body></html>")
                        }),
                    };
                    // The client may hang up first; the test asserts on what it received.
                    let _sent = stream.write_all(&reply).await;
                });
            }
        });
        origin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loopback_fetcher() -> HttpFetcher {
        HttpFetcher::new(AddressPolicy::PublicAndLoopback).expect("the client builds")
    }

    fn address(origin: &str, path: &str) -> Url {
        Url::parse(&format!("{origin}{path}")).expect("test address parses")
    }

    #[tokio::test]
    async fn with_a_proxy_every_request_goes_through_it_with_its_credentials() {
        let policy = AddressPolicy::PublicAndLoopback;
        let proxy_address = test_server::spawn_proxy().await;
        // A name that resolves nowhere: only the proxy can have answered for it.
        let page_url = Url::parse("http://shop.invalid/keyboards").expect("test address parses");

        let proxy = Proxy::parse(&format!("http://buyer:s3cret@{proxy_address}"), policy)
            .await
            .expect("the tests may use a local proxy");
        let fetcher = HttpFetcher::with_proxy(policy, Some(&proxy)).expect("the client builds");
        let page = fetcher.fetch(&page_url).await.expect("the proxy answers");
        assert!(
            page.html
                .contains("Through the proxy: http://shop.invalid/keyboards"),
            "{}",
            page.html
        );

        let wrong = Proxy::parse(&format!("http://buyer:wrong@{proxy_address}"), policy)
            .await
            .expect("the tests may use a local proxy");
        let refused = HttpFetcher::with_proxy(policy, Some(&wrong))
            .expect("the client builds")
            .fetch(&page_url)
            .await
            .expect_err("the proxy refuses these credentials");
        assert!(matches!(refused, EngineError::Status(407)), "got {refused}");

        // Without the proxy, the same address reaches nothing.
        let direct = HttpFetcher::new(policy).expect("the client builds");
        assert!(direct.fetch(&page_url).await.is_err());
    }

    #[tokio::test]
    async fn an_office_document_is_handed_over_whatever_the_server_calls_it() {
        let origin = test_server::spawn().await;
        let fetcher =
            HttpFetcher::new(AddressPolicy::PublicAndLoopback).expect("the client builds");
        let minutes = address(&origin, "/minutes");
        match fetcher
            .fetch_any(&minutes)
            .await
            .expect("the file is served")
        {
            Fetched::Office { bytes, final_url } => {
                assert_eq!(
                    crate::office::kind_of(&bytes),
                    Some(crate::office::Kind::Word)
                );
                assert_eq!(final_url, minutes);
            }
            other => panic!("not read as an office document: {other:?}"),
        }
        fetcher
            .fetch(&minutes)
            .await
            .expect_err("an office document is not a page");
    }

    #[tokio::test]
    async fn a_pdf_is_handed_over_as_a_document_whatever_the_server_calls_it() {
        let origin = test_server::spawn().await;
        let fetcher =
            HttpFetcher::new(AddressPolicy::PublicAndLoopback).expect("the client builds");
        let report = address(&origin, "/report");
        match fetcher
            .fetch_any(&report)
            .await
            .expect("the file is served")
        {
            Fetched::Pdf { bytes, final_url } => {
                assert_eq!(bytes, crate::pdf::tests::sample_pdf("Quarterly report"));
                assert_eq!(final_url, report);
            }
            Fetched::Office { .. } => panic!("read as an office document"),
            Fetched::Page(page) => panic!("read as a page: {}", page.html),
        }
        let error = fetcher
            .fetch(&report)
            .await
            .expect_err("a PDF is not a page");
        assert_eq!(error.to_string(), "a PDF document, not a web page");
    }

    #[tokio::test]
    async fn the_public_fetcher_refuses_this_machine() {
        let origin = test_server::spawn().await;
        let fetcher = HttpFetcher::new(AddressPolicy::PublicOnly).expect("the client builds");
        let error = fetcher
            .fetch(&address(&origin, "/"))
            .await
            .expect_err("loopback must be refused");
        assert!(
            matches!(error, EngineError::Guard(GuardError::PrivateAddress(_))),
            "got {error}"
        );
    }

    #[tokio::test]
    async fn the_public_fetcher_cannot_connect_to_a_host_name_of_this_machine() {
        let origin = test_server::spawn().await;
        let fetcher = HttpFetcher::new(AddressPolicy::PublicOnly).expect("the client builds");
        let by_name = address(&origin.replace("127.0.0.1", "localhost"), "/");
        let error = fetcher
            .fetch(&by_name)
            .await
            .expect_err("localhost must not be reached");
        assert!(matches!(error, EngineError::Failed(_)), "got {error}");
    }

    #[tokio::test]
    async fn a_page_is_fetched() {
        let origin = test_server::spawn().await;
        let page = loopback_fetcher()
            .fetch(&address(&origin, "/"))
            .await
            .expect("the page is served");
        assert_eq!(page.final_url.as_str(), format!("{origin}/"));
        assert_eq!(page.engine, Engine::Http);
        assert!(page.html.contains("Hello from the test server."));
    }

    #[tokio::test]
    async fn redirects_are_followed_to_the_final_address() {
        let origin = test_server::spawn().await;
        let page = loopback_fetcher()
            .fetch(&address(&origin, "/redirect"))
            .await
            .expect("the redirect is followed");
        assert_eq!(page.final_url.path(), "/final");
        assert!(page.html.contains("Hello from the test server."));
    }

    #[tokio::test]
    async fn a_redirect_to_a_private_address_is_refused() {
        let origin = test_server::spawn().await;
        let error = loopback_fetcher()
            .fetch(&address(&origin, "/to-private"))
            .await
            .expect_err("10.0.0.1 must be refused");
        assert!(matches!(error, EngineError::Failed(_)), "got {error}");
    }

    #[tokio::test]
    async fn a_response_past_the_limit_is_dropped_while_it_downloads() {
        use crate::budget::{Budget, BudgetError, Limits};

        let origin = test_server::spawn().await;
        let home = address(&origin, "/");
        let fetcher = loopback_fetcher();
        let limits = Limits {
            response: 40,
            total: 1000,
        };
        let too_large = Budget::new(limits)
            .scope(fetcher.fetch(&home))
            .await
            .expect_err("the page is longer than 40 bytes");
        assert!(
            matches!(too_large, EngineError::TooLarge(BudgetError::Response(40))),
            "got {too_large}"
        );
        let file = fetcher
            .fetch_file(&home, 10)
            .await
            .expect_err("the file is longer than 10 bytes");
        assert!(
            matches!(file, EngineError::TooLarge(BudgetError::Response(10))),
            "got {file}"
        );
        assert_eq!(
            fetcher
                .fetch_file(&home, 10_000)
                .await
                .expect("the file is under the limit"),
            test_server::PAGE.as_bytes()
        );
    }

    #[tokio::test]
    async fn every_read_of_a_call_counts_against_its_budget() {
        use crate::budget::{Budget, BudgetError, Limits};

        let origin = test_server::spawn().await;
        let home = address(&origin, "/");
        let fetcher = loopback_fetcher();
        let limits = Limits {
            response: 10_000,
            total: test_server::PAGE.len() as u64 + 10,
        };
        let (first, second, third) = Budget::new(limits)
            .scope(async {
                (
                    fetcher.fetch(&home).await,
                    fetcher.fetch(&home).await,
                    fetcher.fetch(&home).await,
                )
            })
            .await;
        assert!(first.is_ok(), "the first read fits the budget");
        for refused in [second, third] {
            let error = refused.expect_err("the budget is spent");
            assert!(
                matches!(error, EngineError::TooLarge(BudgetError::Total(_))),
                "got {error}"
            );
        }
    }

    #[tokio::test]
    async fn a_document_comes_with_the_address_its_redirects_ended_at() {
        let origin = test_server::spawn().await;
        let (bytes, served_from) = loopback_fetcher()
            .fetch_raw(&address(&origin, "/redirect"))
            .await
            .expect("the redirect is followed");
        assert_eq!(served_from.path(), "/final");
        assert_eq!(bytes, test_server::PAGE.as_bytes());
    }

    #[tokio::test]
    async fn an_http_error_is_reported_with_its_status() {
        let origin = test_server::spawn().await;
        let error = loopback_fetcher()
            .fetch(&address(&origin, "/missing"))
            .await
            .expect_err("404 is an error");
        assert!(matches!(error, EngineError::Status(404)), "got {error}");
    }

    #[tokio::test]
    async fn an_empty_page_is_an_error() {
        let origin = test_server::spawn().await;
        for path in ["/blank", "/shell"] {
            let error = loopback_fetcher()
                .fetch(&address(&origin, path))
                .await
                .expect_err("a page without content is an error");
            assert!(matches!(error, EngineError::Empty), "{path}: got {error}");
        }
    }
}
