//! Plain HTTP fetch: one request, no JavaScript.

use std::sync::Arc;
use std::time::Duration;

use spider::page::{Page, validate_empty};
use spider::reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue};
use spider::reqwest::redirect::Policy;
use spider::{Client, ClientBuilder};
use url::Url;

use super::{Engine, EngineError, FetchedPage};
use crate::guard::{AddressPolicy, GuardError, GuardedResolver, check_url};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REDIRECTS: usize = 10;
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";

#[derive(Debug, thiserror::Error)]
#[error("the HTTP client could not be built: {0}")]
pub struct ClientError(String);

#[derive(Debug, Clone)]
pub struct HttpFetcher {
    client: Client,
    policy: AddressPolicy,
}

impl HttpFetcher {
    pub fn new(policy: AddressPolicy) -> Result<Self, ClientError> {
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

        let client = ClientBuilder::new()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirects)
            .dns_resolver(Arc::new(GuardedResolver::new(policy)))
            // A proxy would resolve host names itself and bypass the resolver above.
            .no_proxy()
            .build()
            .map_err(|error| ClientError(error.to_string()))?;

        Ok(Self { client, policy })
    }

    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, EngineError> {
        // A literal address never goes through the resolver, so it is checked here.
        check_url(url, self.policy)?;
        let page = Page::new_page(url.as_str(), &self.client).await;
        let html = page.get_html();

        if let Some(reason) = page.error_status.as_ref().filter(|_| html.is_empty()) {
            return Err(EngineError::Failed(reason.clone()));
        }
        // Checked before the status: spider relabels a successful answer without content as 504.
        if is_blank(&html) {
            return Err(EngineError::Empty);
        }
        if !page.status_code.is_success() {
            return Err(EngineError::Status(page.status_code.as_u16()));
        }

        let final_url = Url::parse(page.get_url_final())
            .map_err(|_| GuardError::Invalid(page.get_url_final().to_owned()))?;
        Ok(FetchedPage {
            html,
            final_url,
            engine: Engine::Http,
        })
    }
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

    fn response(status: &str, extra_header: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{extra_header}\r\n{body}",
            body.len()
        )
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
                    let path = text.split_whitespace().nth(1).unwrap_or("/");
                    let reply = match path {
                        "/" | "/final" => response("200 OK", "", PAGE),
                        "/redirect" => response("302 Found", "Location: /final\r\n", ""),
                        "/to-private" => {
                            response("302 Found", "Location: http://10.0.0.1/\r\n", "")
                        }
                        "/blank" => response("200 OK", "", ""),
                        "/shell" => {
                            response("200 OK", "", "<html><head></head><body></body></html>")
                        }
                        _ => response("404 Not Found", "", "<html><body>missing</body></html>"),
                    };
                    // The client may hang up first; the test asserts on what it received.
                    let _sent = stream.write_all(reply.as_bytes()).await;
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
