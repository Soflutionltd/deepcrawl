//! The Chrome installed on this machine, headless: the last resort for pages that
//! refuse everything that is not a real browser.
//!
//! One Chrome is started on first use and kept for the life of the server. It runs in
//! its own throwaway profile, so it shares nothing with the user's browser.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EventRequestPaused, FailRequestParams,
};
use chromiumoxide::cdp::browser_protocol::network::ErrorReason;
use chromiumoxide::page::Page;
use futures::StreamExt;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use url::Url;

use super::{Engine, EngineError, FetchedPage};
use crate::guard::{AddressPolicy, GuardError, check_host, check_url};

/// Environment variable naming the Chrome executable, when the installed one is not wanted.
pub const CHROME_PATH_VARIABLE: &str = "DEEPCRAWL_CHROME";
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
const PAGE_TIMEOUT: Duration = Duration::from_secs(40);
const SETTLE_INTERVAL: Duration = Duration::from_millis(250);
/// The page is read once its text stopped growing, or after this many looks at it.
const SETTLE_LOOKS: usize = 24;
const VISIBLE_TEXT_LENGTH: &str = "document.body ? document.body.innerText.length : 0";

struct Session {
    browser: Browser,
    events: JoinHandle<()>,
    profile: PathBuf,
}

pub struct ChromeFetcher {
    policy: AddressPolicy,
    /// Held for a whole page read: Chrome reads one page at a time, which also
    /// keeps this machine's address from hammering a site.
    session: Mutex<Option<Session>>,
}

impl ChromeFetcher {
    pub fn new(policy: AddressPolicy) -> Self {
        Self {
            policy,
            session: Mutex::new(None),
        }
    }

    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, EngineError> {
        let mut slot = self.session.lock().await;
        let session = match slot.take() {
            Some(session) => session,
            None => Session::launch().await?,
        };
        let outcome =
            match tokio::time::timeout(PAGE_TIMEOUT, read_page(&session.browser, url, self.policy))
                .await
            {
                Ok(outcome) => outcome,
                Err(_) => Err(EngineError::Timeout(PAGE_TIMEOUT.as_secs())),
            };
        // A Chrome that failed or hung is not trusted with the next page.
        match &outcome {
            Ok(_) | Err(EngineError::Guard(_)) | Err(EngineError::Empty) => *slot = Some(session),
            Err(_) => session.close().await,
        }
        outcome
    }

    /// Quits Chrome and removes its profile. Called once, when the server stops.
    pub async fn shutdown(&self) {
        if let Some(session) = self.session.lock().await.take() {
            session.close().await;
        }
    }
}

impl Session {
    async fn launch() -> Result<Self, EngineError> {
        let profile = std::env::temp_dir().join(format!("deepcrawl-chrome-{}", std::process::id()));
        let mut config = BrowserConfig::builder()
            .new_headless_mode()
            .hide()
            .enable_request_intercept()
            .user_data_dir(&profile)
            .window_size(1366, 900)
            .launch_timeout(LAUNCH_TIMEOUT);
        if let Some(executable) = std::env::var_os(CHROME_PATH_VARIABLE) {
            config = config.chrome_executable(PathBuf::from(executable));
        }
        let config = config.build().map_err(EngineError::Unavailable)?;
        let (browser, mut handler) = Browser::launch(config)
            .await
            .map_err(|error| EngineError::Unavailable(error.to_string()))?;
        // The handler drives every exchange with Chrome. A message it cannot decode
        // (a CDP event newer than the library) is not a reason to stop driving.
        let events = tokio::spawn(async move { while handler.next().await.is_some() {} });
        Ok(Self {
            browser,
            events,
            profile,
        })
    }

    async fn close(mut self) {
        // Closing is best effort: if Chrome already died there is nothing left to
        // close, and `kill` below covers a Chrome that does not answer.
        if self.browser.close().await.is_err() {
            self.browser.kill().await;
        }
        let _exit = self.browser.wait().await;
        self.events.abort();
        let _removed = tokio::fs::remove_dir_all(&self.profile).await;
    }
}

async fn read_page(
    browser: &Browser,
    url: &Url,
    policy: AddressPolicy,
) -> Result<FetchedPage, EngineError> {
    let page = browser.new_page("about:blank").await.map_err(failed)?;
    let gate = spawn_request_gate(&page, policy).await?;
    let outcome = navigate_and_read(&page, url, policy).await;
    gate.abort();
    // The tab is gone with the browser at the latest; a failed close changes nothing for the caller.
    let _closed = page.close().await;
    outcome
}

async fn navigate_and_read(
    page: &Page,
    url: &Url,
    policy: AddressPolicy,
) -> Result<FetchedPage, EngineError> {
    // Headless Chrome announces itself in its user agent; sites that refuse it do not refuse Chrome.
    let agent = page
        .user_agent()
        .await
        .map_err(failed)?
        .replace("HeadlessChrome", "Chrome");
    page.set_user_agent(agent).await.map_err(failed)?;
    page.goto(url.as_str()).await.map_err(failed)?;
    settle(page).await;

    let current = page.url().await.map_err(failed)?.unwrap_or_default();
    let final_url = Url::parse(&current).map_err(|_| GuardError::Invalid(current.clone()))?;
    check_url(&final_url, policy)?;
    check_host(&final_url, policy).await?;

    let html = page.content().await.map_err(failed)?;
    if html.trim().is_empty() {
        return Err(EngineError::Empty);
    }
    Ok(FetchedPage {
        html,
        final_url,
        engine: Engine::Chrome,
    })
}

/// Waits until the visible text of the page stops growing.
async fn settle(page: &Page) {
    let mut previous = None;
    for _ in 0..SETTLE_LOOKS {
        tokio::time::sleep(SETTLE_INTERVAL).await;
        // The evaluation fails while the page navigates; that look simply does not count.
        let length = match page.evaluate(VISIBLE_TEXT_LENGTH).await {
            Ok(result) => result.into_value::<u64>().ok(),
            Err(_) => None,
        };
        if length.is_some_and(|characters| characters > 0) && length == previous {
            return;
        }
        previous = length;
    }
}

/// Answers every request Chrome is about to send: public addresses go through, the rest fail.
///
/// This is what applies the address policy to redirects, frames and subresources,
/// which Chrome resolves and follows on its own.
async fn spawn_request_gate(
    page: &Page,
    policy: AddressPolicy,
) -> Result<JoinHandle<()>, EngineError> {
    let mut paused = page
        .event_listener::<EventRequestPaused>()
        .await
        .map_err(failed)?;
    let page = page.clone();
    Ok(tokio::spawn(async move {
        let mut verdicts: HashMap<String, bool> = HashMap::new();
        while let Some(event) = paused.next().await {
            let allowed = request_allowed(&event.request.url, policy, &mut verdicts).await;
            let answered = if allowed {
                page.execute(ContinueRequestParams::new(event.request_id.clone()))
                    .await
                    .is_ok()
            } else {
                page.execute(FailRequestParams::new(
                    event.request_id.clone(),
                    ErrorReason::AddressUnreachable,
                ))
                .await
                .is_ok()
            };
            // Chrome no longer listens: the page was closed, there is nothing more to gate.
            if !answered {
                break;
            }
        }
    }))
}

async fn request_allowed(
    raw_url: &str,
    policy: AddressPolicy,
    verdicts: &mut HashMap<String, bool>,
) -> bool {
    let Ok(url) = Url::parse(raw_url) else {
        return false;
    };
    match local_scheme_verdict(url.scheme()) {
        Some(verdict) => return verdict,
        None if check_url(&url, policy).is_err() => return false,
        None => {}
    }
    let Some(host) = url.host_str().map(str::to_owned) else {
        return false;
    };
    if let Some(known) = verdicts.get(&host) {
        return *known;
    }
    let verdict = check_host(&url, policy).await.is_ok();
    verdicts.insert(host, verdict);
    verdict
}

/// Verdict for schemes that never reach the network (`Some`), `None` for http and https.
fn local_scheme_verdict(scheme: &str) -> Option<bool> {
    match scheme {
        "http" | "https" => None,
        "data" | "blob" | "about" => Some(true),
        // file:, chrome:, ftp: and anything else have no business in a page read from the web.
        _ => Some(false),
    }
}

fn failed(error: chromiumoxide::error::CdpError) -> EngineError {
    EngineError::Failed(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_request_gate_lets_public_addresses_and_inline_data_through() {
        let mut verdicts = HashMap::new();
        let policy = AddressPolicy::PublicOnly;
        for allowed in [
            "https://1.1.1.1/script.js",
            "data:text/plain,hi",
            "blob:https://example.org/1",
            "about:blank",
        ] {
            assert!(
                request_allowed(allowed, policy, &mut verdicts).await,
                "{allowed} must go through"
            );
        }
    }

    #[tokio::test]
    async fn the_request_gate_fails_everything_local() {
        let mut verdicts = HashMap::new();
        let policy = AddressPolicy::PublicOnly;
        for refused in [
            "http://127.0.0.1:5173/",
            "http://localhost:3000/api",
            "http://192.168.1.1/",
            "http://[::1]/",
            "http://169.254.169.254/latest/meta-data",
            "file:///etc/passwd",
            "chrome://settings",
            "ftp://example.org/file",
            "not a url",
        ] {
            assert!(
                !request_allowed(refused, policy, &mut verdicts).await,
                "{refused} must fail"
            );
        }
        assert_eq!(verdicts.get("localhost"), Some(&false));
    }
}
