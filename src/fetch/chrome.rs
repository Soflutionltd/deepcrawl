//! The Chrome installed on this machine, headless: the last resort for pages that
//! refuse everything that is not a real browser.
//!
//! One Chrome is started on first use and kept for the life of the server. It runs in
//! its own throwaway profile, so it shares nothing with the user's browser, and each
//! page is read in a browser context of its own, so pages share nothing with each other.
//!
//! Everything Chrome sends goes through the local gate (see [`super::gate`]), which is
//! where the address policy and the download budget of a tool call are enforced.
//!
//! It is also the only engine that can show a page: screenshots are taken here.
//! And the only one that can act on a page before reading it: click, type, scroll, wait.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use chromiumoxide::auth::Credentials;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::browser::{
    BrowserContextId, SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use chromiumoxide::cdp::browser_protocol::emulation::SetDeviceMetricsOverrideParams;
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EventRequestPaused, FailRequestParams,
};
use chromiumoxide::cdp::browser_protocol::input::InsertTextParams;
use chromiumoxide::cdp::browser_protocol::network::ErrorReason;
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, CaptureScreenshotParams, DialogType, EventJavascriptDialogOpening,
    HandleJavaScriptDialogParams, Viewport,
};
use chromiumoxide::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams,
};
use chromiumoxide::element::Element;
use chromiumoxide::page::Page;
use futures::StreamExt;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use url::Url;

use super::gate::{Gate, LEASE_PASSWORD, Lease};
use super::{Engine, EngineError, FetchedPage};
use crate::budget::{Budget, BudgetError};
use crate::guard::{AddressPolicy, GuardError, check_host, check_url};

/// Environment variable naming the Chrome executable, when the installed one is not wanted.
pub const CHROME_PATH_VARIABLE: &str = "DEEPCRAWL_CHROME";
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
const PAGE_TIMEOUT: Duration = Duration::from_secs(40);
const SETTLE_INTERVAL: Duration = Duration::from_millis(250);
/// The page is read once its text stopped growing, or after this many looks at it.
const SETTLE_LOOKS: usize = 24;
const VISIBLE_TEXT_LENGTH: &str = "document.body ? document.body.innerText.length : 0";
/// The window pages are read in, and the one a screenshot shows unless asked otherwise.
pub const DEFAULT_WIDTH: u32 = 1366;
pub const DEFAULT_HEIGHT: u32 = 900;
/// The tallest image a screenshot of a whole page may be: beyond it, hosts refuse the image.
pub const MAX_SHOT_HEIGHT: u32 = 8000;
const JPEG_QUALITY: i64 = 85;
/// How long Chrome has to answer a request that takes it no time: its first one, and the one to close.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// A visit with actions takes longer than a read: each click may load a page.
const VISIT_TIMEOUT: Duration = Duration::from_secs(90);
/// How long `Action::WaitFor` looks for its element.
const WAIT_FOR_LIMIT: Duration = Duration::from_secs(10);
const SCROLL_TO_BOTTOM: &str = "window.scrollTo(0, document.documentElement.scrollHeight)";
/// What has the focus, judged just before text is typed: text goes to the element that has
/// the focus, which is not always the one that was clicked (a label, a wrapper, a script
/// that moves the focus). Answers `text` for a field text may go to, `secret` for one that
/// takes a password, a payment detail or a one-time code, `none` for anything else.
const FOCUSED_FIELD: &str = "(() => { \
    let field = document.activeElement; \
    while (field && field.shadowRoot && field.shadowRoot.activeElement) { \
        field = field.shadowRoot.activeElement; \
    } \
    if (!field) return 'none'; \
    const tag = field.tagName.toLowerCase(); \
    const type = (field.getAttribute('type') || 'text').toLowerCase(); \
    const typed = ['text', 'search', 'email', 'url', 'tel', 'number', 'password']; \
    const takesText = tag === 'textarea' || field.isContentEditable \
        || (tag === 'input' && typed.includes(type)); \
    if (!takesText) return 'none'; \
    const said = ['autocomplete', 'name', 'id', 'placeholder', 'aria-label'] \
        .map((attribute) => field.getAttribute(attribute) || '') \
        .join(' ').replace(/([a-z])([A-Z])/g, '$1 $2').toLowerCase(); \
    const anywhere = /password|passwd|passphrase|passcode|card|cvv|cvc|iban|one-time|onetime/; \
    const asAWord = /(^|[^a-z])(pass|pwd|otp|ssn|cc[-_ ]?(num|number|exp|csc|name))([^a-z]|$)/; \
    const secret = { test: (text) => anywhere.test(text) || asAWord.test(text) }; \
    return type === 'password' || secret.test(said) ? 'secret' : 'text'; })()";

/// One thing done on a page before it is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Clicks the first element the selector matches.
    Click(String),
    /// Types the text into the first element the selector matches.
    Type {
        selector: String,
        text: String,
    },
    /// Presses a key in the element last clicked or typed into, the page otherwise.
    Press(String),
    /// Scrolls the first element the selector matches into view.
    ScrollTo(String),
    ScrollToBottom,
    Wait(Duration),
    /// Waits until an element matches the selector, [`WAIT_FOR_LIMIT`] at most.
    WaitFor(String),
}

/// How an action is named in an error. The text typed is left out: it is the caller's.
impl fmt::Display for Action {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Click(selector) => write!(formatter, "click \"{selector}\""),
            Self::Type { selector, .. } => write!(formatter, "type into \"{selector}\""),
            Self::Press(key) => write!(formatter, "press {key}"),
            Self::ScrollTo(selector) => write!(formatter, "scroll to \"{selector}\""),
            Self::ScrollToBottom => formatter.write_str("scroll to the bottom"),
            Self::Wait(time) => write!(formatter, "wait {} ms", time.as_millis()),
            Self::WaitFor(selector) => write!(formatter, "wait for \"{selector}\""),
        }
    }
}

/// A page after the actions asked for, and what it looks like when that was asked too.
#[derive(Debug, Clone)]
pub struct Visit {
    pub page: FetchedPage,
    pub screenshot: Option<Screenshot>,
}

/// The image format of a screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotFormat {
    Png,
    Jpeg,
}

impl ShotFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// What a screenshot shows: a window of this size, or the page from its top at this width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub full_page: bool,
    pub format: ShotFormat,
}

/// A page as Chrome displayed it.
#[derive(Debug, Clone)]
pub struct Screenshot {
    /// Address of the page once redirects were followed.
    pub final_url: Url,
    /// The image, base64-encoded as Chrome hands it over.
    pub base64: String,
    pub format: ShotFormat,
    pub width: u32,
    pub height: u32,
    /// Height of the whole page, when it was taller than the image.
    pub cut_from: Option<u32>,
}

struct Session {
    browser: Browser,
    events: JoinHandle<()>,
    profile: PathBuf,
}

pub struct ChromeFetcher {
    policy: AddressPolicy,
    /// The local proxy Chrome is started with: everything it sends goes through it.
    gate: Arc<Gate>,
    /// Held for a whole page read: Chrome reads one page at a time, which also
    /// keeps this machine's address from hammering a site.
    session: Mutex<Option<Session>>,
    /// Tells the page being read that the server is stopping: Chrome is not kept
    /// waiting for a visit that may last a minute and a half.
    stopping: Notify,
    /// Set once the server is stopping, for the page that asks for Chrome after the notice.
    stopped: AtomicBool,
}

impl ChromeFetcher {
    pub fn new(policy: AddressPolicy, gate: Arc<Gate>) -> Self {
        Self {
            policy,
            gate,
            session: Mutex::new(None),
            stopping: Notify::new(),
            stopped: AtomicBool::new(false),
        }
    }

    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, EngineError> {
        let policy = self.policy;
        self.with_page(PAGE_TIMEOUT, async |page| {
            read_page(page, url, policy).await
        })
        .await
    }

    /// Opens the page, does the actions in order, then reads what the page has become.
    /// The first action that fails stops the visit, and nothing is returned.
    pub async fn interact(
        &self,
        url: &Url,
        actions: &[Action],
        shot: Option<Shot>,
    ) -> Result<Visit, EngineError> {
        let policy = self.policy;
        // How far the visit got, for the case where it has to be cut short.
        let reached = AtomicUsize::new(0);
        let visited = self
            .with_page(VISIT_TIMEOUT, async |page| {
                visit_page(page, url, policy, actions, shot, &reached).await
            })
            .await;
        match visited {
            Err(EngineError::Timeout(seconds)) => {
                let during = match actions.get(reached.load(Ordering::Relaxed).wrapping_sub(1)) {
                    Some(action) => format!(
                        "during action {} ({action})",
                        reached.load(Ordering::Relaxed)
                    ),
                    None => "while the page was loading".to_owned(),
                };
                Err(EngineError::Failed(format!(
                    "the visit was stopped after {seconds} s, {during}: nothing is returned"
                )))
            }
            other => other,
        }
    }

    /// Displays the page and returns what it looks like.
    pub async fn screenshot(&self, url: &Url, shot: Shot) -> Result<Screenshot, EngineError> {
        let policy = self.policy;
        self.with_page(PAGE_TIMEOUT, async |page| {
            capture_page(page, url, policy, shot).await
        })
        .await
    }

    /// Runs one job in a fresh tab of the Chrome of this server, started if need be.
    async fn with_page<T>(
        &self,
        limit: Duration,
        job: impl AsyncFnOnce(&Page) -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        let stopping = || EngineError::Unavailable("the server is stopping".to_owned());
        let mut slot = self.session.lock().await;
        // Listening before the flag is read: a stop between the two is caught by one or the other.
        let stop = self.stopping.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if self.stopped.load(Ordering::SeqCst) {
            return Err(stopping());
        }
        // What the page downloads is counted against the tool call that asked for it.
        let budget = Budget::current();
        let lease = self.gate.lease(budget.clone()).await?;
        let session = match slot.take() {
            Some(session) => session,
            None => Session::launch(lease.server()).await?,
        };
        let outcome = tokio::select! {
            read = tokio::time::timeout(limit, in_gated_tab(&session.browser, self.policy, &lease, job)) => {
                read.unwrap_or(Err(EngineError::Timeout(limit.as_secs())))
            }
            () = &mut stop => Err(stopping()),
        };
        // A page cut short by the budget is not the page: what Chrome made of it is not returned.
        let outcome = match budget.spend(0) {
            Ok(()) => outcome,
            Err(spent) => Err(spent.into()),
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
        // The page being read gives up, which closes its Chrome and frees the lock below;
        // a page that asks for Chrome from now on is refused before one is started.
        self.stopped.store(true, Ordering::SeqCst);
        self.stopping.notify_waiters();
        if let Some(session) = self.session.lock().await.take() {
            session.close().await;
        }
    }
}

impl Session {
    async fn launch(gate: &str) -> Result<Self, EngineError> {
        let profile = std::env::temp_dir().join(format!("deepcrawl-chrome-{}", std::process::id()));
        let mut config = BrowserConfig::builder()
            .new_headless_mode()
            .hide()
            .enable_request_intercept()
            .user_data_dir(&profile)
            .window_size(DEFAULT_WIDTH, DEFAULT_HEIGHT)
            .launch_timeout(LAUNCH_TIMEOUT);
        // A page gets one tab: what it opens beside it would load outside the request gate.
        config = config.arg("block-new-web-contents");
        // Everything goes through the gate, this machine's own addresses included: Chrome
        // would otherwise reach them directly. The token is asked for page by page.
        config = config
            .arg(("proxy-server", gate))
            .arg(("proxy-bypass-list", "<-loopback>"))
            // WebRTC sends UDP, which no proxy sees: it is left with the proxied routes only.
            .arg(("force-webrtc-ip-handling-policy", "disable_non_proxied_udp"));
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
        let session = Self {
            browser,
            events,
            profile,
        };
        // A click must never write a file on this machine. This is also the first thing
        // Chrome is asked: one that started but does not answer is found out here.
        let refused = tokio::time::timeout(
            ANSWER_TIMEOUT,
            session.browser.execute(SetDownloadBehaviorParams::new(
                SetDownloadBehaviorBehavior::Deny,
            )),
        )
        .await;
        let trouble = match refused {
            Ok(Ok(_)) => return Ok(session),
            Ok(Err(error)) => format!("Chrome would not refuse downloads: {error}"),
            Err(_) => format!(
                "Chrome started but gave no answer within {} s; a sandbox around this server may keep Chrome from running",
                ANSWER_TIMEOUT.as_secs()
            ),
        };
        session.close().await;
        Err(EngineError::Unavailable(trouble))
    }

    async fn close(mut self) {
        // Closing is best effort: if Chrome already died there is nothing left to
        // close, and `kill` below covers a Chrome that does not answer, or not in time.
        let closed = tokio::time::timeout(ANSWER_TIMEOUT, self.browser.close()).await;
        if !matches!(closed, Ok(Ok(_))) {
            self.browser.kill().await;
        }
        // Killed, Chrome is gone at once; a process that still does not exit is left to the system.
        let _exit = tokio::time::timeout(ANSWER_TIMEOUT, self.browser.wait()).await;
        self.events.abort();
        let _removed = tokio::fs::remove_dir_all(&self.profile).await;
    }
}

/// Opens a tab whose every request passes the address policy, in a browser context of
/// its own (no cookie, no storage, no cache from another page), runs the job in it,
/// then closes the tab and throws the context away.
async fn in_gated_tab<T>(
    browser: &Browser,
    policy: AddressPolicy,
    lease: &Lease,
    job: impl AsyncFnOnce(&Page) -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    let context = browser
        .create_browser_context(CreateBrowserContextParams::default())
        .await
        .map_err(failed)?;
    let outcome = in_context(browser, &context, policy, lease, job).await;
    // The context is gone with the browser at the latest; a failed disposal changes nothing for the caller.
    let _disposed = browser.dispose_browser_context(context).await;
    outcome
}

async fn in_context<T>(
    browser: &Browser,
    context: &BrowserContextId,
    policy: AddressPolicy,
    lease: &Lease,
    job: impl AsyncFnOnce(&Page) -> Result<T, EngineError>,
) -> Result<T, EngineError> {
    // A click must never write a file on this machine, in this context as in the first one.
    browser
        .execute(
            SetDownloadBehaviorParams::builder()
                .behavior(SetDownloadBehaviorBehavior::Deny)
                .browser_context_id(context.clone())
                .build()
                .map_err(EngineError::Failed)?,
        )
        .await
        .map_err(failed)?;
    let tab = CreateTargetParams::builder()
        .url("about:blank")
        .browser_context_id(context.clone())
        .build()
        .map_err(EngineError::Failed)?;
    let page = browser.new_page(tab).await.map_err(failed)?;
    // The gate only serves the page that presents the token of this read.
    page.authenticate(Credentials {
        username: lease.token().to_owned(),
        password: LEASE_PASSWORD.to_owned(),
    })
    .await
    .map_err(failed)?;
    let gate = spawn_request_gate(&page, policy).await?;
    let dialogs = spawn_dialog_dismisser(&page).await?;
    let outcome = job(&page).await;
    gate.abort();
    dialogs.abort();
    // The tab is gone with its context; a failed close changes nothing for the caller.
    let _closed = page.close().await;
    outcome
}

/// The HTML of the page as it stands, refused when it is more than a page may weigh.
async fn html_of(page: &Page) -> Result<String, EngineError> {
    let html = page.content().await.map_err(failed)?;
    let limit = Budget::current().response_limit();
    if html.len() as u64 > limit {
        return Err(BudgetError::Response(limit).into());
    }
    if html.trim().is_empty() {
        return Err(EngineError::Empty);
    }
    Ok(html)
}

async fn read_page(
    page: &Page,
    url: &Url,
    policy: AddressPolicy,
) -> Result<FetchedPage, EngineError> {
    let final_url = open(page, url, policy).await?;
    let html = html_of(page).await?;
    Ok(FetchedPage {
        html,
        final_url,
        engine: Engine::Chrome,
    })
}

async fn capture_page(
    page: &Page,
    url: &Url,
    policy: AddressPolicy,
    shot: Shot,
) -> Result<Screenshot, EngineError> {
    // Before the page loads, so that it is laid out once, at the width asked for.
    resize(page, shot.width, shot.height).await?;
    let final_url = open(page, url, policy).await?;
    shoot(page, shot, final_url).await
}

async fn visit_page(
    page: &Page,
    url: &Url,
    policy: AddressPolicy,
    actions: &[Action],
    shot: Option<Shot>,
    reached: &AtomicUsize,
) -> Result<Visit, EngineError> {
    if let Some(shot) = shot {
        resize(page, shot.width, shot.height).await?;
    }
    open(page, url, policy).await?;

    let mut focused: Option<Element> = None;
    for (index, action) in actions.iter().enumerate() {
        reached.store(index + 1, Ordering::Relaxed);
        perform(page, action, &mut focused)
            .await
            .map_err(|reason| {
                EngineError::Failed(format!("action {} ({action}) failed: {reason}", index + 1))
            })?;
    }

    // A click may have led anywhere: where the page is now is judged like a first address.
    let final_url = landed(page, policy).await?;
    let html = html_of(page).await?;
    let screenshot = match shot {
        Some(shot) => Some(shoot(page, shot, final_url.clone()).await?),
        None => None,
    };
    Ok(Visit {
        page: FetchedPage {
            html,
            final_url,
            engine: Engine::Chrome,
        },
        screenshot,
    })
}

/// Does one action; the reason it could not be done is worded for the caller.
async fn perform(
    page: &Page,
    action: &Action,
    focused: &mut Option<Element>,
) -> Result<(), String> {
    let said = |error: chromiumoxide::error::CdpError| error.to_string();
    match action {
        Action::Click(selector) => {
            let element = find(page, selector).await?;
            element.scroll_into_view().await.map_err(said)?;
            element.click().await.map_err(said)?;
            settle(page).await;
            *focused = Some(element);
        }
        Action::Type { selector, text } => {
            let element = find(page, selector).await?;
            element.scroll_into_view().await.map_err(said)?;
            element.click().await.map_err(said)?;
            // Judged after the click, on what has the focus: that is where the text goes.
            let focus: String = page
                .evaluate(FOCUSED_FIELD)
                .await
                .map_err(said)?
                .into_value()
                .map_err(|error| error.to_string())?;
            match focus.as_str() {
                "text" => {}
                "secret" => {
                    return Err(
                        "the text would go into a password, payment or one-time-code field: deepcrawl does not type into those"
                            .to_owned(),
                    );
                }
                _ => {
                    return Err(
                        "clicking it does not put the cursor in a text field of this page"
                            .to_owned(),
                    );
                }
            }
            // Inserted as text, not key by key: accents and other alphabets go through.
            page.execute(InsertTextParams::new(text.as_str()))
                .await
                .map_err(said)?;
            *focused = Some(element);
        }
        Action::Press(key) => {
            let element = match focused.as_ref() {
                Some(element) => element,
                None => focused.insert(find(page, "body").await?),
            };
            element.press_key(key).await.map_err(said)?;
            settle(page).await;
        }
        Action::ScrollTo(selector) => {
            find(page, selector)
                .await?
                .scroll_into_view()
                .await
                .map_err(said)?;
            settle(page).await;
        }
        Action::ScrollToBottom => {
            page.evaluate(SCROLL_TO_BOTTOM).await.map_err(said)?;
            settle(page).await;
        }
        Action::Wait(time) => tokio::time::sleep(*time).await,
        Action::WaitFor(selector) => {
            let looks = WAIT_FOR_LIMIT.as_millis() / SETTLE_INTERVAL.as_millis();
            let mut found = false;
            for _ in 0..looks {
                if page.find_element(selector.as_str()).await.is_ok() {
                    found = true;
                    break;
                }
                tokio::time::sleep(SETTLE_INTERVAL).await;
            }
            if !found {
                return Err(format!(
                    "no element matched within {} s",
                    WAIT_FOR_LIMIT.as_secs()
                ));
            }
        }
    }
    Ok(())
}

async fn find(page: &Page, selector: &str) -> Result<Element, String> {
    page.find_element(selector)
        .await
        .map_err(|_| "no element matches on the page as it is now".to_owned())
}

/// Takes the image of a page that is already loaded.
async fn shoot(page: &Page, shot: Shot, final_url: Url) -> Result<Screenshot, EngineError> {
    let (height, cut_from) = if shot.full_page {
        let height = page_height(page).await?.min(MAX_SHOT_HEIGHT);
        // A window as tall as the image: what the page only loads once in view gets loaded.
        resize(page, shot.width, height).await?;
        settle(page).await;
        // Measured again: sections sized after the window grew with it, and what was
        // loaded in passing made the page longer.
        let grown = page_height(page).await?;
        (height, (grown > height).then_some(grown))
    } else {
        (shot.height, None)
    };

    let mut capture = CaptureScreenshotParams::builder().format(match shot.format {
        ShotFormat::Png => CaptureScreenshotFormat::Png,
        ShotFormat::Jpeg => CaptureScreenshotFormat::Jpeg,
    });
    // The window as it stands, wherever the page was scrolled to; the whole page from its top.
    if shot.full_page {
        capture = capture.clip(Viewport {
            x: 0.0,
            y: 0.0,
            width: f64::from(shot.width),
            height: f64::from(height),
            scale: 1.0,
        });
    }
    if shot.format == ShotFormat::Jpeg {
        capture = capture.quality(JPEG_QUALITY);
    }
    let captured = page.execute(capture.build()).await.map_err(failed)?;
    let base64: &str = captured.result.data.as_ref();
    if base64.is_empty() {
        return Err(EngineError::Empty);
    }
    Ok(Screenshot {
        final_url,
        base64: base64.to_owned(),
        format: shot.format,
        width: shot.width,
        height,
        cut_from,
    })
}

/// Height of the whole page, in the pixels of its layout.
async fn page_height(page: &Page) -> Result<u32, EngineError> {
    let metrics = page.layout_metrics().await.map_err(failed)?;
    Ok(metrics.css_content_size.height.ceil().max(1.0) as u32)
}

async fn resize(page: &Page, width: u32, height: u32) -> Result<(), EngineError> {
    page.execute(SetDeviceMetricsOverrideParams::new(
        i64::from(width),
        i64::from(height),
        1.0,
        false,
    ))
    .await
    .map_err(failed)?;
    Ok(())
}

/// Loads the address in the tab, waits for the page to settle and returns where it ended up.
async fn open(page: &Page, url: &Url, policy: AddressPolicy) -> Result<Url, EngineError> {
    // Headless Chrome announces itself in its user agent; sites that refuse it do not refuse Chrome.
    let agent = page
        .user_agent()
        .await
        .map_err(failed)?
        .replace("HeadlessChrome", "Chrome");
    page.set_user_agent(agent).await.map_err(failed)?;
    page.goto(url.as_str()).await.map_err(failed)?;
    settle(page).await;
    landed(page, policy).await
}

/// Where the tab is now, refused like any address when it is off limits.
async fn landed(page: &Page, policy: AddressPolicy) -> Result<Url, EngineError> {
    let current = page.url().await.map_err(failed)?.unwrap_or_default();
    let final_url = Url::parse(&current).map_err(|_| GuardError::Invalid(current.clone()))?;
    check_url(&final_url, policy)?;
    check_host(&final_url, policy).await?;
    Ok(final_url)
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

/// Answers the dialogs a page opens (alert, confirm, prompt), which would otherwise
/// freeze it until the visit runs out of time. A question is answered no; leaving a
/// page that asks to be kept open is allowed.
async fn spawn_dialog_dismisser(page: &Page) -> Result<JoinHandle<()>, EngineError> {
    let mut opened = page
        .event_listener::<EventJavascriptDialogOpening>()
        .await
        .map_err(failed)?;
    let page = page.clone();
    Ok(tokio::spawn(async move {
        while let Some(dialog) = opened.next().await {
            let leave = dialog.r#type == DialogType::Beforeunload;
            // Chrome no longer listens: the page was closed, there is nothing more to answer.
            if page
                .execute(HandleJavaScriptDialogParams::new(leave))
                .await
                .is_err()
            {
                break;
            }
        }
    }))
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
    use crate::proxy::Proxy;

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
    #[ignore = "starts the Chrome installed on this machine"]
    async fn chrome_goes_through_the_proxy_and_answers_its_question() {
        let policy = AddressPolicy::PublicAndLoopback;
        let proxy_address = crate::fetch::http::test_server::spawn_proxy().await;
        let proxy = Proxy::parse(&format!("http://buyer:s3cret@{proxy_address}"), policy)
            .await
            .expect("the tests may use a local proxy");
        let chrome = ChromeFetcher::new(policy, Arc::new(Gate::new(policy, Some(proxy))));
        // A name that resolves nowhere: only the proxy can have answered for it.
        let page_url = Url::parse("http://shop.invalid/keyboards").expect("test address parses");
        let read = chrome.fetch(&page_url).await;
        chrome.shutdown().await;
        let page = read.expect("the proxy answers");
        assert!(
            page.html
                .contains("Through the proxy: http://shop.invalid/keyboards"),
            "{}",
            page.html
        );
    }

    async fn visit(actions: &[Action]) -> Result<Visit, EngineError> {
        let origin = crate::fetch::http::test_server::spawn().await;
        let policy = AddressPolicy::PublicAndLoopback;
        let chrome = ChromeFetcher::new(policy, Arc::new(Gate::new(policy, None)));
        let page_url = Url::parse(&format!("{origin}/interactive")).expect("test address parses");
        let visited = chrome.interact(&page_url, actions, None).await;
        chrome.shutdown().await;
        visited
    }

    #[tokio::test]
    #[ignore = "starts the Chrome installed on this machine"]
    async fn actions_are_done_in_order_and_the_page_they_leave_is_read() {
        let visited = visit(&[
            Action::Click("#more".to_owned()),
            Action::WaitFor("#details".to_owned()),
            Action::Type {
                selector: "#search".to_owned(),
                text: "clavier mécanique à 89 € ? Ça, oui".to_owned(),
            },
            Action::Press("Enter".to_owned()),
            // A dialog is answered and a link that opens a tab is kept in none: neither stops the visit.
            Action::Click("#ask".to_owned()),
            Action::Click("#popup".to_owned()),
            Action::ScrollToBottom,
            Action::Wait(Duration::from_millis(50)),
        ])
        .await
        .expect("every action can be done");
        let html = visited.page.html;
        assert!(html.contains("Shown after the click."), "{html}");
        assert!(
            html.contains("Searched: clavier mécanique à 89 € ? Ça, oui"),
            "{html}"
        );
        assert!(html.contains("After the dialog."), "{html}");
        assert!(visited.page.final_url.path().ends_with("/interactive"));
    }

    #[tokio::test]
    #[ignore = "starts the Chrome installed on this machine"]
    async fn an_action_that_cannot_be_done_stops_the_visit_and_says_which() {
        let missing = visit(&[
            Action::Click("#more".to_owned()),
            Action::Click("#nowhere".to_owned()),
        ])
        .await
        .expect_err("nothing matches the second selector");
        assert_eq!(
            missing.to_string(),
            "action 2 (click \"#nowhere\") failed: no element matches on the page as it is now"
        );

        // The field itself, then the ways round it: its label, a wrapper that gives it the
        // focus, a text field that is a password by its name, a field that hands the focus on.
        for field in [
            "#password",
            "#card",
            "#code",
            "#label",
            "#wrapper",
            "#plain",
            "#trap",
            "#camel",
            "#number",
        ] {
            let secret = visit(&[Action::Type {
                selector: field.to_owned(),
                text: "hunter2".to_owned(),
            }])
            .await
            .expect_err("secret fields are never typed into");
            let said = secret.to_string();
            assert!(
                said.ends_with("deepcrawl does not type into those"),
                "{field}: {said}"
            );
            assert!(!said.contains("hunter2"), "{said}");
        }

        // A field whose name only contains such a word by chance takes text.
        let harmless = visit(&[
            Action::Type {
                selector: "#travellers".to_owned(),
                text: "2 adults".to_owned(),
            },
            Action::Press("Enter".to_owned()),
        ])
        .await
        .expect("passengers is not a password");
        assert!(harmless.page.html.contains("Travellers: 2 adults"));

        let nowhere = visit(&[Action::Type {
            selector: "#prose".to_owned(),
            text: "hello".to_owned(),
        }])
        .await
        .expect_err("a paragraph takes no text");
        assert!(
            nowhere
                .to_string()
                .ends_with("clicking it does not put the cursor in a text field of this page"),
            "{nowhere}"
        );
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
