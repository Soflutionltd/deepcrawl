//! Reads a page with the cheapest engine that gets its content: a plain request,
//! then Moli, then Chrome. An engine is only tried when the one before it failed
//! or came back with a page that does not look like the real content.

use std::sync::Arc;

use url::Url;

use super::chrome::{Action, ChromeFetcher, Screenshot, Shot};
use super::gate::Gate;
use super::http::{ClientError, Fetched, HttpFetcher};
use super::moli::MoliFetcher;
use super::{Engine, EngineError};
use crate::extract::{ExtractOptions, Extracted, extract};
use crate::guard::{AddressPolicy, GuardError, check_host, check_url, parse_url};
use crate::office::OfficeReader;
use crate::pdf::PdfReader;
use crate::proxy::Proxy;

/// Below this many characters of markdown, a page may be a JavaScript shell: the next engine is asked.
const THIN_LIMIT: usize = 500;
/// Anti-bot pages are short; a long page that merely mentions a captcha is not one.
const CHALLENGE_LIMIT: usize = 2000;
/// A short page naming cookies this many times is a consent screen, not the content.
const CONSENT_MENTIONS: usize = 3;
const CHALLENGE_MARKERS: [&str; 13] = [
    "just a moment",
    "verify you are human",
    "verifying you are human",
    "are you a robot",
    "not a robot",
    "captcha",
    "access denied",
    "unusual traffic",
    "pardon our interruption",
    "request blocked",
    "attention required",
    "enable javascript",
    "javascript is not available",
];
/// Titles blocking layers give their pages. The body of such a page often names none of the
/// markers above ("Sorry, you have been blocked"), so the title is read as well.
const BLOCK_TITLES: [&str; 14] = [
    "attention required",
    "just a moment",
    "access denied",
    "access to this page has been denied",
    "request unsuccessful",
    "you have been blocked",
    "pardon our interruption",
    "robot check",
    "are you a robot",
    "security check",
    "403 forbidden",
    "too many requests",
    "accès refusé",
    "vous avez été bloqué",
];

/// Where the ladder starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Start {
    /// The plain request first.
    Request,
    /// Straight to the engines that run JavaScript.
    Browser,
    /// The plain request and nothing after it: no browser is started for the page.
    RequestOnly,
}

impl Start {
    fn rungs(self) -> &'static [Engine] {
        match self {
            Self::Request => &[Engine::Http, Engine::Moli, Engine::Chrome],
            Self::Browser => &[Engine::Moli, Engine::Chrome],
            Self::RequestOnly => &[Engine::Http],
        }
    }
}

/// A page that was read, and by what.
#[derive(Debug, Clone)]
pub struct Reading {
    pub page_url: Url,
    pub engine: Engine,
    pub extracted: Extracted,
    /// Why what was read may not be the real content of the page, when there is a doubt.
    /// `None` for a page an engine read in full, or that two engines agree is short.
    pub caveat: Option<String>,
    /// True for a document read as text, a PDF or an office document: there is no HTML of it to give or to filter.
    pub document: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Guard(#[from] GuardError),
    #[error("{url} could not be read ({attempts})")]
    Unreadable { url: String, attempts: String },
}

/// What one engine's page looks like once converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quality {
    Full,
    /// Real text, but so little that a later engine may see more.
    Thin,
    /// A short page that is mostly about cookies: the consent screen shown instead of the content.
    ConsentWall,
    Challenge,
    NoText,
}

/// A reading kept in case no engine does better.
#[derive(Debug)]
struct Fallback {
    reading: Reading,
    quality: Quality,
    /// The page as the engine returned it, for callers that want more than its text.
    html: String,
}

#[derive(Debug)]
enum Step {
    Return(Fallback),
    Keep(Fallback),
}

/// Decides what a short reading is worth next to the one already kept.
fn weigh(kept: Option<Fallback>, newcomer: Fallback) -> Step {
    let Some(kept) = kept else {
        return Step::Keep(newcomer);
    };
    let length = |fallback: &Fallback| fallback.reading.extracted.markdown.chars().count();
    match (kept.quality, newcomer.quality) {
        // Any real text beats a consent screen; a second consent screen changes nothing.
        (Quality::ConsentWall, Quality::ConsentWall) => Step::Keep(kept),
        (Quality::ConsentWall, _) => Step::Keep(newcomer),
        (_, Quality::ConsentWall) => Step::Keep(kept),
        _ if saw_more(length(&kept), length(&newcomer)) => Step::Keep(newcomer),
        // Two engines agree the page is short: it is short, the lighter engine's reading stands.
        _ => Step::Return(kept),
    }
}

/// Judges a page by its title first, then by its text.
fn judge_page(title: &str, markdown: &str) -> Quality {
    let quality = judge(markdown);
    let short_enough = markdown.chars().count() < CHALLENGE_LIMIT;
    let lowered_title = title.to_lowercase();
    if quality != Quality::NoText
        && short_enough
        && BLOCK_TITLES
            .iter()
            .any(|marker| lowered_title.contains(marker))
    {
        Quality::Challenge
    } else {
        quality
    }
}

/// What to tell the reader about a reading no engine confirmed.
fn caveat(fallback: &Fallback, attempts: &[String], start: Start) -> String {
    let length = fallback.reading.extracted.markdown.chars().count();
    let what = match fallback.quality {
        Quality::ConsentWall => {
            "this looks like a cookie consent screen shown instead of the page".to_owned()
        }
        _ => format!(
            "only {length} characters were read, which may be an error page or a page whose content is loaded by JavaScript"
        ),
    };
    if start == Start::RequestOnly {
        // Nothing else was allowed to try: saying that no engine did better would be false.
        format!("{what}; no browser was tried, as asked (browser: \"never\")")
    } else if attempts.is_empty() {
        format!("{what}; no engine read more")
    } else {
        format!(
            "{what}; the other engines did not do better ({})",
            attempts.join("; ")
        )
    }
}

fn judge(markdown: &str) -> Quality {
    let length = markdown.chars().count();
    if length == 0 {
        return Quality::NoText;
    }
    if length < CHALLENGE_LIMIT {
        let lowered = markdown.to_lowercase();
        if CHALLENGE_MARKERS
            .iter()
            .any(|marker| lowered.contains(marker))
        {
            return Quality::Challenge;
        }
        if lowered.matches("cookie").count() >= CONSENT_MENTIONS {
            return Quality::ConsentWall;
        }
    }
    if length < THIN_LIMIT {
        Quality::Thin
    } else {
        Quality::Full
    }
}

/// True when no heavier engine should be tried: the server itself said the page does
/// not exist, or the page is more than this server reads.
///
/// Chrome does not report the status of what it loads: asked for such a page, it would
/// bring back the site's "not found" page and pass it off as the content. Blocking
/// layers answer 403, 429 or 503, which still send the request to the next engine.
fn page_is_gone(error: &EngineError) -> bool {
    matches!(
        error,
        EngineError::Status(404 | 410) | EngineError::TooLarge(_)
    )
}

/// True when a heavier engine saw clearly more of a thin page than the engine before it.
fn saw_more(previous_length: usize, length: usize) -> bool {
    length * 10 > previous_length * 12
}

pub struct Ladder {
    policy: AddressPolicy,
    http: HttpFetcher,
    moli: Option<MoliFetcher>,
    /// Always present outside the tests.
    chrome: Option<ChromeFetcher>,
    pdf: Option<PdfReader>,
    office: Option<OfficeReader>,
}

impl Ladder {
    #[cfg(test)]
    pub fn new() -> Result<Self, ClientError> {
        Self::with_proxy(None)
    }

    /// The ladder of the server: public addresses only, through the proxy when there is one.
    pub fn with_proxy(proxy: Option<Proxy>) -> Result<Self, ClientError> {
        let policy = AddressPolicy::PublicOnly;
        let http = HttpFetcher::with_proxy(policy, proxy.as_ref())?;
        // The browser engines reach the web, and the proxy when there is one, through the gate.
        let gate = Arc::new(Gate::new(policy, proxy));
        Ok(Self {
            policy,
            http,
            moli: MoliFetcher::embedded(policy, Arc::clone(&gate)),
            chrome: Some(ChromeFetcher::new(policy, gate)),
            pdf: PdfReader::embedded(),
            office: OfficeReader::embedded(),
        })
    }

    /// A ladder with its first rung only, so that a test never starts a browser.
    #[cfg(test)]
    pub fn request_only(policy: AddressPolicy) -> Result<Self, ClientError> {
        Ok(Self {
            policy,
            http: HttpFetcher::new(policy)?,
            moli: None,
            chrome: None,
            pdf: None,
            office: None,
        })
    }

    /// Quits the browser this ladder may have started.
    pub async fn shutdown(&self) {
        if let Some(chrome) = &self.chrome {
            chrome.shutdown().await;
        }
    }

    pub fn policy(&self) -> AddressPolicy {
        self.policy
    }

    /// The plain-request engine, for documents that are not pages: robots.txt, sitemaps.
    pub fn http(&self) -> &HttpFetcher {
        &self.http
    }

    pub async fn read(
        &self,
        raw_url: &str,
        options: ExtractOptions,
        start: Start,
    ) -> Result<Reading, ReadError> {
        let (reading, _html) = self.read_with_html(raw_url, options, start).await?;
        Ok(reading)
    }

    /// Like [`Ladder::read`], and also returns the HTML of the page that was read.
    pub async fn read_with_html(
        &self,
        raw_url: &str,
        options: ExtractOptions,
        start: Start,
    ) -> Result<(Reading, String), ReadError> {
        let url = parse_url(raw_url, self.policy)?;
        check_host(&url, self.policy).await?;

        let mut attempts = Vec::new();
        let mut kept: Option<Fallback> = None;
        for engine in start.rungs() {
            let page = match self.fetch_with(*engine, &url).await {
                Ok(Fetched::Page(page)) => page,
                // A document, not a page: no browser would read it better.
                Ok(Fetched::Pdf { bytes, final_url }) => {
                    let read = match &self.pdf {
                        Some(reader) => reader.read(&bytes).await.map_err(|e| e.to_string()),
                        None => Err(NO_READER.to_owned()),
                    };
                    return document_read(read, final_url, &url, *engine);
                }
                Ok(Fetched::Office { bytes, final_url }) => {
                    let read = match &self.office {
                        Some(reader) => reader.read(&bytes).await.map_err(|e| e.to_string()),
                        None => Err(NO_READER.to_owned()),
                    };
                    return document_read(read, final_url, &url, *engine);
                }
                Err(EngineError::Guard(refusal)) => return Err(refusal.into()),
                Err(error) => {
                    attempts.push(format!("{engine}: {error}"));
                    if page_is_gone(&error) {
                        break;
                    }
                    continue;
                }
            };
            let extracted = match extract(&page.html, &page.final_url, options) {
                Ok(extracted) => extracted,
                Err(error) => {
                    attempts.push(format!("{engine}: {error}"));
                    continue;
                }
            };
            let reading = Reading {
                page_url: page.final_url,
                engine: page.engine,
                extracted,
                caveat: None,
                document: false,
            };
            match judge_page(&reading.extracted.title, &reading.extracted.markdown) {
                Quality::Full => return Ok((reading, page.html)),
                Quality::Challenge => attempts.push(format!("{engine}: anti-bot page")),
                Quality::NoText => attempts.push(format!("{engine}: no text")),
                quality @ (Quality::Thin | Quality::ConsentWall) => {
                    let newcomer = Fallback {
                        reading,
                        quality,
                        html: page.html,
                    };
                    match weigh(kept.take(), newcomer) {
                        Step::Return(fallback) => return Ok((fallback.reading, fallback.html)),
                        Step::Keep(fallback) => kept = Some(fallback),
                    }
                }
            }
        }

        match kept {
            // No engine read the page in full and no two agreed on a short one: what was
            // kept is handed over, with the reason not to take it for the page.
            Some(mut fallback) => {
                fallback.reading.caveat = Some(caveat(&fallback, &attempts, start));
                Ok((fallback.reading, fallback.html))
            }
            None => Err(ReadError::Unreadable {
                url: url.into(),
                attempts: attempts.join("; "),
            }),
        }
    }

    /// What the page looks like in Chrome, the only engine that displays pages.
    pub async fn screenshot(&self, raw_url: &str, shot: Shot) -> Result<Screenshot, ReadError> {
        let url = parse_url(raw_url, self.policy)?;
        check_host(&url, self.policy).await?;
        let captured = match &self.chrome {
            Some(chrome) => chrome.screenshot(&url, shot).await,
            None => Err(EngineError::Unavailable("turned off".to_owned())),
        };
        match captured {
            Ok(screenshot) => Ok(screenshot),
            Err(EngineError::Guard(refusal)) => Err(refusal.into()),
            Err(error) => Err(ReadError::Unreadable {
                url: url.into(),
                attempts: format!("{}: {error}", Engine::Chrome),
            }),
        }
    }

    /// The HTML of a page as Chrome loads it, with no engine tried before: for the pages
    /// known to turn away everything that is not a browser.
    pub async fn chrome_html(&self, url: &Url) -> Result<String, String> {
        check_url(url, self.policy).map_err(|refusal| refusal.to_string())?;
        check_host(url, self.policy)
            .await
            .map_err(|refusal| refusal.to_string())?;
        match &self.chrome {
            Some(chrome) => chrome
                .fetch(url)
                .await
                .map(|page| page.html)
                .map_err(|error| error.to_string()),
            None => Err("turned off".to_owned()),
        }
    }

    /// The page as it is once Chrome did the actions on it, and its image when asked for.
    pub async fn interact(
        &self,
        raw_url: &str,
        actions: &[Action],
        options: ExtractOptions,
        shot: Option<Shot>,
    ) -> Result<(Reading, Option<Screenshot>), ReadError> {
        let url = parse_url(raw_url, self.policy)?;
        check_host(&url, self.policy).await?;
        let unreadable = |reason: String| ReadError::Unreadable {
            url: url.clone().into(),
            attempts: format!("{}: {reason}", Engine::Chrome),
        };
        let visited = match &self.chrome {
            Some(chrome) => chrome.interact(&url, actions, shot).await,
            None => Err(EngineError::Unavailable("turned off".to_owned())),
        };
        let visit = match visited {
            Ok(visit) => visit,
            Err(EngineError::Guard(refusal)) => return Err(refusal.into()),
            Err(error) => return Err(unreadable(error.to_string())),
        };
        let extracted = extract(&visit.page.html, &visit.page.final_url, options)
            .map_err(|error| unreadable(error.to_string()))?;
        let reading = Reading {
            page_url: visit.page.final_url,
            engine: visit.page.engine,
            extracted,
            caveat: None,
            document: false,
        };
        Ok((reading, visit.screenshot))
    }

    async fn fetch_with(&self, engine: Engine, url: &Url) -> Result<Fetched, EngineError> {
        match engine {
            Engine::Http => self.http.fetch_any(url).await,
            Engine::Moli => match &self.moli {
                Some(moli) => moli.fetch(url).await.map(Fetched::Page),
                None => Err(EngineError::Unavailable(
                    "this program could not find its own executable".to_owned(),
                )),
            },
            Engine::Chrome => match &self.chrome {
                Some(chrome) => chrome.fetch(url).await.map(Fetched::Page),
                None => Err(EngineError::Unavailable("turned off".to_owned())),
            },
        }
    }
}

/// Why a document is not read when this program could not find its own executable.
const NO_READER: &str =
    "the document reader is not available (this program could not find its own executable)";

/// The text of a document as a reading, with a plain HTML copy for callers that keep
/// pages; or why the document was not read.
fn document_read(
    read: Result<String, String>,
    final_url: Url,
    asked: &Url,
    engine: Engine,
) -> Result<(Reading, String), ReadError> {
    let markdown = read.map_err(|error| ReadError::Unreadable {
        url: asked.clone().into(),
        attempts: format!("{engine}: {error}"),
    })?;
    let title = final_url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or_default()
        .to_owned();
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><pre>{}</pre></body></html>",
        escape_html(&title),
        escape_html(&markdown)
    );
    let reading = Reading {
        page_url: final_url,
        engine: Engine::Http,
        extracted: Extracted {
            title,
            description: String::new(),
            markdown,
            links: Vec::new(),
            images: Vec::new(),
        },
        caveat: None,
        document: true,
    };
    Ok((reading, html))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_page_is_full_even_when_it_mentions_a_captcha() {
        let article = format!(
            "How a captcha works. {}",
            "Readers solve a puzzle. ".repeat(120)
        );
        assert_eq!(judge(&article), Quality::Full);
    }

    #[test]
    fn short_challenge_pages_are_recognised() {
        for page in [
            "Just a moment...\n\nChecking your browser before accessing the site.",
            "Access Denied\n\nYou don't have permission to access this server.",
            "Please enable JavaScript to continue using this application.",
            "Saisissez les caractères ci-dessous. CAPTCHA",
        ] {
            assert_eq!(judge(page), Quality::Challenge, "{page}");
        }
    }

    #[test]
    fn short_pages_are_thin_and_empty_ones_have_no_text() {
        assert_eq!(
            judge("This domain is for use in documentation examples."),
            Quality::Thin
        );
        assert_eq!(judge(""), Quality::NoText);
        assert_eq!(judge(&"word ".repeat(100)), Quality::Full);
    }

    fn reading(engine: Engine, markdown: &str) -> Reading {
        Reading {
            page_url: Url::parse("https://example.org/").expect("test address parses"),
            engine,
            extracted: Extracted {
                title: String::new(),
                description: String::new(),
                markdown: markdown.to_owned(),
                links: Vec::new(),
                images: Vec::new(),
            },
            caveat: None,
            document: false,
        }
    }

    #[test]
    fn a_block_page_is_recognised_by_its_title() {
        let body =
            "Sorry, you have been stopped.\n\nYou are unable to access this site. Ray ID: 8f2a.";
        assert_eq!(judge(body), Quality::Thin, "the text alone says nothing");
        assert_eq!(
            judge_page("Attention Required! | Cloudflare", body),
            Quality::Challenge
        );
        assert_eq!(
            judge_page("Request unsuccessful. Incapsula incident ID", body),
            Quality::Challenge
        );
        assert_eq!(judge_page("Accès refusé", body), Quality::Challenge);
        // An article about being blocked is long, and is not a block page.
        let article = "Why sites answer 403 Forbidden. ".repeat(100);
        assert_eq!(
            judge_page("403 Forbidden explained", &article),
            Quality::Full
        );
        assert_eq!(judge_page("A short page", body), Quality::Thin);
        assert_eq!(judge_page("Access denied", ""), Quality::NoText);
    }

    #[test]
    fn an_unconfirmed_reading_says_why_it_may_not_be_the_page() {
        let short = candidate(Engine::Http, "Loading the application", Quality::Thin);
        assert_eq!(
            caveat(
                &short,
                &["moli: HTTP 403".to_owned(), "chrome: no text".to_owned()],
                Start::Request
            ),
            "only 23 characters were read, which may be an error page or a page whose content is loaded by JavaScript; the other engines did not do better (moli: HTTP 403; chrome: no text)"
        );
        let wall = candidate(
            Engine::Moli,
            "cookies cookies cookies",
            Quality::ConsentWall,
        );
        assert_eq!(
            caveat(&wall, &[], Start::Browser),
            "this looks like a cookie consent screen shown instead of the page; no engine read more"
        );
        // With the browser left out, nothing else tried: the reading does not claim otherwise.
        assert_eq!(
            caveat(&short, &[], Start::RequestOnly),
            "only 23 characters were read, which may be an error page or a page whose content is loaded by JavaScript; no browser was tried, as asked (browser: \"never\")"
        );
    }

    #[tokio::test]
    async fn a_short_page_only_one_engine_could_read_carries_a_caveat() {
        let origin = crate::fetch::http::test_server::spawn().await;
        let ladder =
            Ladder::request_only(AddressPolicy::PublicAndLoopback).expect("the ladder builds");
        let options = ExtractOptions {
            main_content_only: true,
            include_links: true,
            include_images: true,
        };
        let short = ladder
            .read(&format!("{origin}/"), options, Start::Request)
            .await
            .expect("the short page is read");
        let caveat = short
            .caveat
            .expect("a short page nobody confirmed has a caveat");
        assert!(caveat.contains("moli: not available"), "{caveat}");

        let full = ladder
            .read(&format!("{origin}/site/"), options, Start::Request)
            .await
            .expect("the long page is read");
        assert_eq!(full.caveat, None);
    }

    fn candidate(engine: Engine, markdown: &str, quality: Quality) -> Fallback {
        Fallback {
            reading: reading(engine, markdown),
            quality,
            html: format!("<p>{markdown}</p>"),
        }
    }

    fn keep(engine: Engine, markdown: &str, quality: Quality) -> Option<Fallback> {
        Some(candidate(engine, markdown, quality))
    }

    #[test]
    fn a_short_page_about_cookies_is_a_consent_screen() {
        let wall = "Let us know your cookie preferences. We use cookies to run the site. Accept all cookies?";
        assert_eq!(judge(wall), Quality::ConsentWall);
        assert_eq!(judge("We bake one cookie a day."), Quality::Thin);
    }

    #[test]
    fn the_first_short_reading_is_kept_and_the_next_engine_asked() {
        let step = weigh(None, candidate(Engine::Http, "short", Quality::Thin));
        assert!(matches!(step, Step::Keep(fallback) if fallback.reading.engine == Engine::Http));
    }

    #[test]
    fn two_engines_agreeing_on_a_short_page_end_the_climb() {
        let kept = keep(Engine::Http, "a short page", Quality::Thin);
        let step = weigh(
            kept,
            candidate(Engine::Moli, "a short page!", Quality::Thin),
        );
        assert!(matches!(
            step,
            Step::Return(fallback)
                if fallback.reading.engine == Engine::Http && fallback.html == "<p>a short page</p>"
        ));
    }

    #[test]
    fn a_reading_with_clearly_more_text_replaces_the_kept_one() {
        let kept = keep(Engine::Http, "shell", Quality::Thin);
        let step = weigh(
            kept,
            candidate(
                Engine::Moli,
                "the rendered page with its text",
                Quality::Thin,
            ),
        );
        assert!(matches!(step, Step::Keep(fallback) if fallback.reading.engine == Engine::Moli));
    }

    #[test]
    fn real_text_beats_a_consent_screen_whatever_their_lengths() {
        let wall = "cookies cookies cookies and a long explanation of them";
        let step = weigh(
            keep(Engine::Moli, wall, Quality::ConsentWall),
            candidate(Engine::Chrome, "the page", Quality::Thin),
        );
        assert!(matches!(step, Step::Keep(fallback) if fallback.reading.engine == Engine::Chrome));

        let step = weigh(
            keep(Engine::Http, "the page", Quality::Thin),
            candidate(Engine::Moli, wall, Quality::ConsentWall),
        );
        assert!(matches!(step, Step::Keep(fallback) if fallback.reading.engine == Engine::Http));
    }

    #[test]
    fn a_heavier_engine_must_see_clearly_more_to_replace_a_reading() {
        assert!(!saw_more(130, 130));
        assert!(!saw_more(130, 150));
        assert!(saw_more(130, 400));
        assert!(saw_more(0, 1));
    }

    #[test]
    fn the_browser_start_skips_the_plain_request() {
        assert_eq!(
            Start::Request.rungs(),
            [Engine::Http, Engine::Moli, Engine::Chrome]
        );
        assert_eq!(Start::Browser.rungs(), [Engine::Moli, Engine::Chrome]);
        assert_eq!(Start::RequestOnly.rungs(), [Engine::Http]);
    }

    #[test]
    fn only_a_missing_page_ends_the_climb() {
        assert!(page_is_gone(&EngineError::Status(404)));
        assert!(page_is_gone(&EngineError::Status(410)));
        for blocked in [403, 429, 500, 503] {
            assert!(!page_is_gone(&EngineError::Status(blocked)), "{blocked}");
        }
        assert!(!page_is_gone(&EngineError::Empty));
    }

    #[tokio::test]
    async fn a_page_the_server_says_is_missing_is_not_asked_of_the_next_engine() {
        let origin = crate::fetch::http::test_server::spawn().await;
        let ladder =
            Ladder::request_only(AddressPolicy::PublicAndLoopback).expect("the ladder builds");
        let options = ExtractOptions {
            main_content_only: true,
            include_links: true,
            include_images: true,
        };
        let missing = format!("{origin}/missing");
        let error = ladder
            .read(&missing, options, Start::Request)
            .await
            .expect_err("the page does not exist");
        assert_eq!(
            error.to_string(),
            format!("{missing} could not be read (http: HTTP 404)")
        );

        // An empty answer is not a verdict on the page: the other engines are asked.
        let blank = format!("{origin}/blank");
        let error = ladder
            .read(&blank, options, Start::Request)
            .await
            .expect_err("the page is empty");
        assert!(error.to_string().contains("moli: not available"), "{error}");
        assert!(
            error.to_string().contains("chrome: not available"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_refused_address_is_never_handed_to_an_engine() {
        let ladder = Ladder::new().expect("the ladder builds");
        let options = ExtractOptions {
            main_content_only: true,
            include_links: true,
            include_images: true,
        };
        for refused in [
            "http://127.0.0.1:5173/",
            "http://localhost:5173/",
            "file:///etc/hosts",
        ] {
            for start in [Start::Request, Start::Browser, Start::RequestOnly] {
                let error = ladder
                    .read(refused, options, start)
                    .await
                    .expect_err("the address is refused");
                assert!(
                    matches!(error, ReadError::Guard(_)),
                    "{refused}: got {error}"
                );
            }
        }
    }
}
