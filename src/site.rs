//! Whole-site reading: the map of a site's pages, and the crawl that reads them.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::join_all;
use regex::{Regex, RegexBuilder};
use url::Url;

use crate::cache::Cache;
use crate::extract::ExtractOptions;
use crate::fetch::ladder::{Ladder, ReadError, Reading, Start};
use crate::guard::{check_host, parse_url};
use crate::robots::Robots;
use crate::sitemap;

/// Pages of one site read at the same time.
const CRAWL_CONCURRENCY: usize = 4;
/// A crawl stops starting new pages after this long, so the call returns before a client gives up on it.
pub const CRAWL_BUDGET: Duration = Duration::from_secs(90);
const MAP_BUDGET: Duration = Duration::from_secs(45);
const MAX_SITEMAP_FILES: usize = 20;
/// A site without a sitemap is mapped by following its links: pages up to this many links
/// away from the page given are read for their links, and no more than this many of them.
const MAP_WALK_DEPTH: usize = 2;
const MAP_WALK_PAGES: usize = 20;
/// A page read for its links less than this long ago is not read again.
const MAP_PAGE_AGE: Duration = Duration::from_secs(60 * 60);
/// Tried in this order when robots.txt declares no sitemap.
const USUAL_SITEMAPS: [&str; 3] = ["/sitemap.xml", "/sitemap_index.xml", "/sitemap-index.xml"];
/// Links to these are files, not pages.
const FILE_EXTENSIONS: [&str; 33] = [
    "pdf", "docx", "xlsx", "pptx", "jpg", "jpeg", "png", "gif", "svg", "webp", "avif", "ico",
    "bmp", "css", "js", "mjs", "json", "xml", "rss", "zip", "gz", "tar", "dmg", "exe", "mp4",
    "webm", "mov", "mp3", "wav", "woff", "woff2", "ttf", "otf",
];
/// Every page is stored with all it has, so one cache entry serves any later request.
const PAGE_OPTIONS: ExtractOptions = ExtractOptions {
    main_content_only: true,
    include_links: true,
    include_images: true,
};

pub const MAX_PATTERNS: usize = 20;
const MAX_PATTERN_LENGTH: usize = 200;
/// Keeps a pattern written by a caller from compiling into something huge.
const PATTERN_SIZE_LIMIT: usize = 1 << 20;

/// Which pages of a site a crawl reads or a map lists.
#[derive(Debug, Default)]
pub struct Scope {
    /// When not empty, a page must match one of these.
    include: Vec<Regex>,
    /// A page that matches one of these is left out.
    exclude: Vec<Regex>,
    /// How many links away from the first page a crawl goes; `None` for no limit.
    max_depth: Option<usize>,
}

impl Scope {
    /// Patterns are regular expressions looked for in the path of a page, with its query.
    pub fn new(
        include: &[String],
        exclude: &[String],
        max_depth: Option<usize>,
    ) -> Result<Self, String> {
        let compile = |name: &str, patterns: &[String]| {
            if patterns.len() > MAX_PATTERNS {
                return Err(format!(
                    "{name} holds {} patterns, more than the {MAX_PATTERNS} one call takes",
                    patterns.len()
                ));
            }
            patterns
                .iter()
                .map(|pattern| {
                    if pattern.is_empty() || pattern.chars().count() > MAX_PATTERN_LENGTH {
                        return Err(format!(
                            "{name}: a pattern is between 1 and {MAX_PATTERN_LENGTH} characters long"
                        ));
                    }
                    RegexBuilder::new(pattern)
                        .size_limit(PATTERN_SIZE_LIMIT)
                        .build()
                        .map_err(|_| {
                            format!("{name}: \"{pattern}\" is not a valid regular expression")
                        })
                })
                .collect::<Result<Vec<Regex>, String>>()
        };
        Ok(Self {
            include: compile("includePaths", include)?,
            exclude: compile("excludePaths", exclude)?,
            max_depth,
        })
    }

    /// True when the patterns keep this page.
    fn admits(&self, page: &Url) -> bool {
        let path = match page.query() {
            Some(query) => format!("{}?{query}", page.path()),
            None => page.path().to_owned(),
        };
        let matches = |patterns: &[Regex]| patterns.iter().any(|pattern| pattern.is_match(&path));
        (self.include.is_empty() || matches(&self.include)) && !matches(&self.exclude)
    }

    /// True when a page this many links away from the first one is still read.
    fn reaches(&self, depth: usize) -> bool {
        self.max_depth.is_none_or(|limit| depth <= limit)
    }
}

/// The addresses a site has, as far as its sitemaps and the given page tell.
#[derive(Debug)]
pub struct SiteMap {
    pub host: String,
    /// At most the number asked for.
    pub urls: Vec<String>,
    /// How many were found in all.
    pub found: usize,
    pub from_sitemaps: usize,
    pub from_links: usize,
    pub sitemap_files: usize,
    /// Addresses of the site the patterns left out.
    pub out_of_scope: usize,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct CrawlRequest<'a> {
    pub url: &'a str,
    pub max_pages: usize,
    pub start: Start,
    /// A page read less than this long ago is taken from the cache; zero reads everything again.
    pub max_age: Duration,
    /// The page asked for is always read; the scope decides which of its links are followed.
    pub scope: &'a Scope,
}

#[derive(Debug)]
pub struct CrawledPage {
    pub reading: Reading,
    pub from_cache: bool,
}

#[derive(Debug)]
pub struct Crawl {
    pub host: String,
    pub pages: Vec<CrawledPage>,
    /// One line per page that could not be read.
    pub failures: Vec<String>,
    /// Pages robots.txt asks crawlers not to read.
    pub left_by_robots: usize,
    /// Pages found and not read: the page limit or the time budget was reached first.
    pub not_visited: usize,
    /// Links to pages of the site that the patterns or the depth left out.
    pub out_of_scope: usize,
    pub out_of_time: bool,
    pub notes: Vec<String>,
}

pub struct Site {
    ladder: Arc<Ladder>,
    cache: Option<Cache>,
}

/// The addresses collected for a map, in the order they were found.
struct Collected<'a> {
    site: &'a Url,
    scope: &'a Scope,
    limit: usize,
    urls: Vec<String>,
    seen: HashSet<String>,
    out_of_scope: HashSet<String>,
}

impl Collected<'_> {
    /// The page, when the address belongs to the site and was not known yet.
    fn add(&mut self, address: &str) -> Option<Url> {
        let page = page_of_site(address, self.site)?;
        if !self.scope.admits(&page) {
            self.out_of_scope.insert(page.into());
            return None;
        }
        if !self.seen.insert(page.to_string()) {
            return None;
        }
        if self.urls.len() < self.limit {
            self.urls.push(page.to_string());
        }
        Some(page)
    }

    fn is_full(&self) -> bool {
        self.urls.len() >= self.limit
    }
}

/// What following the links of a site added to its map.
#[derive(Debug, Default)]
struct Walk {
    found: usize,
    pages_read: usize,
    pages_unread: usize,
    /// Pages were still waiting when the page limit or the time budget was reached.
    cut_short: bool,
    notes: Vec<String>,
}

struct PageRead {
    reading: Reading,
    from_cache: bool,
    cache_trouble: Option<String>,
}

impl Site {
    pub fn new(ladder: Arc<Ladder>, cache: Option<Cache>) -> Self {
        Self { ladder, cache }
    }

    pub fn ladder(&self) -> &Ladder {
        &self.ladder
    }

    pub async fn map(
        &self,
        raw_url: &str,
        max_urls: usize,
        scope: &Scope,
    ) -> Result<SiteMap, ReadError> {
        let policy = self.ladder.policy();
        let start = parse_url(raw_url, policy)?;
        check_host(&start, policy).await?;
        let deadline = Instant::now() + MAP_BUDGET;
        let mut notes = Vec::new();
        // Read first: the site that is mapped is the one the address leads to.
        let first_page = match self
            .ladder
            .read(start.as_str(), PAGE_OPTIONS, Start::Request)
            .await
        {
            Err(ReadError::Guard(refusal)) => return Err(refusal.into()),
            outcome => outcome,
        };
        let home = match &first_page {
            Ok(reading) => without_fragment(reading.page_url.clone()),
            Err(_) => start,
        };
        let mut collected = Collected {
            site: &home,
            scope,
            limit: max_urls,
            urls: Vec::new(),
            seen: HashSet::new(),
            out_of_scope: HashSet::new(),
        };

        let robots = self.robots(&home).await;
        let (declared, mut sitemaps_elsewhere) = sitemaps_of_site(robots.sitemaps(), &home);
        let mut usual: VecDeque<Url> = if declared.is_empty() {
            USUAL_SITEMAPS
                .iter()
                .filter_map(|path| home.join(path).ok())
                .collect()
        } else {
            VecDeque::new()
        };
        let mut listed: VecDeque<Url> = declared.into();
        let mut asked = HashSet::new();
        let mut sitemap_files = 0;
        let mut from_sitemaps = 0;
        loop {
            // A usual name is a guess: the next one is only tried while none has answered.
            let (sitemap_url, guessed) = match listed.pop_front() {
                Some(next) => (next, false),
                None if sitemap_files == 0 => match usual.pop_front() {
                    Some(next) => (next, true),
                    None => break,
                },
                None => break,
            };
            if !asked.insert(sitemap_url.to_string()) {
                continue;
            }
            if asked.len() > MAX_SITEMAP_FILES {
                notes.push(format!(
                    "only the first {MAX_SITEMAP_FILES} sitemap files were read"
                ));
                break;
            }
            if Instant::now() >= deadline {
                notes.push(format!(
                    "sitemaps were still being read after {} s: the list is partial",
                    MAP_BUDGET.as_secs()
                ));
                break;
            }
            match self.read_sitemap(&sitemap_url).await {
                Ok(file) => {
                    sitemap_files += 1;
                    for page in &file.pages {
                        if collected.add(page).is_some() {
                            from_sitemaps += 1;
                        }
                    }
                    // Read before the sitemaps still waiting: with a limited number of
                    // files, going down one index reaches pages, going across reaches none.
                    let (children, elsewhere) = sitemaps_of_site(&file.sitemaps, &home);
                    sitemaps_elsewhere += elsewhere;
                    for child in children.into_iter().rev() {
                        listed.push_front(child);
                    }
                }
                Err(_) if guessed => {}
                Err(reason) => notes.push(format!("{sitemap_url}: {reason}")),
            }
        }

        if sitemaps_elsewhere > 0 {
            notes.push(format!(
                "{sitemaps_elsewhere} sitemap addresses are not on the site and were not read"
            ));
        }

        let mut from_links = 0;
        let mut to_follow = VecDeque::new();
        match first_page {
            Ok(reading) => {
                for link in &reading.extracted.links {
                    if let Some(page) = collected.add(link) {
                        from_links += 1;
                        to_follow.push_back((page, 1));
                    }
                }
            }
            Err(error) if collected.seen.is_empty() && collected.out_of_scope.is_empty() => {
                return Err(error);
            }
            Err(error) => notes.push(format!("the links of the page were not read: {error}")),
        }

        // The sitemaps of a site are its own list of pages; without one, its links are all there is.
        if sitemap_files == 0 {
            let walk = self
                .walk(to_follow, &robots, &mut collected, deadline)
                .await;
            from_links += walk.found;
            if walk.pages_read > 0 {
                notes.push(format!(
                    "the site lists no sitemap: {} of its pages were read for their links",
                    walk.pages_read
                ));
            }
            if walk.pages_unread > 0 {
                notes.push(format!(
                    "{} pages could not be read for their links",
                    walk.pages_unread
                ));
            }
            if walk.cut_short {
                notes.push(format!(
                    "links were still waiting to be followed after {MAP_WALK_PAGES} pages or {} s: the list is partial",
                    MAP_BUDGET.as_secs()
                ));
            }
            notes.extend(walk.notes);
        }

        Ok(SiteMap {
            host: host_of(&home),
            found: collected.seen.len(),
            urls: collected.urls,
            from_sitemaps,
            from_links,
            sitemap_files,
            out_of_scope: collected.out_of_scope.len(),
            notes,
        })
    }

    /// Follows the links waiting, nearest first, and adds the pages they lead to.
    /// Pages robots.txt asks crawlers not to read are listed and not read.
    async fn walk(
        &self,
        mut waiting: VecDeque<(Url, usize)>,
        robots: &Robots,
        collected: &mut Collected<'_>,
        deadline: Instant,
    ) -> Walk {
        let mut walk = Walk::default();
        let mut attempted = 0;
        while !waiting.is_empty() && !collected.is_full() {
            if attempted >= MAP_WALK_PAGES || Instant::now() >= deadline {
                // Pages that would not be read anyway are not a reason to call the list partial.
                walk.cut_short = waiting
                    .iter()
                    .any(|(page, _)| robots.allows(page) && is_a_page(page));
                break;
            }
            let room = CRAWL_CONCURRENCY.min(MAP_WALK_PAGES - attempted);
            let mut group = Vec::with_capacity(room);
            while group.len() < room
                && let Some((page, depth)) = waiting.pop_front()
            {
                if robots.allows(&page) && is_a_page(&page) {
                    group.push((page, depth));
                }
            }
            attempted += group.len();
            let read = join_all(
                group
                    .iter()
                    .map(|(page, _)| self.read_page(page, Start::Request, MAP_PAGE_AGE)),
            )
            .await;
            for ((_, depth), outcome) in group.iter().zip(read) {
                let Ok(page) = outcome else {
                    walk.pages_unread += 1;
                    continue;
                };
                walk.pages_read += 1;
                walk.notes.extend(page.cache_trouble);
                for link in &page.reading.extracted.links {
                    if let Some(found) = collected.add(link) {
                        walk.found += 1;
                        if *depth < MAP_WALK_DEPTH {
                            waiting.push_back((found, depth + 1));
                        }
                    }
                }
            }
        }
        walk
    }

    pub async fn crawl(&self, request: CrawlRequest<'_>) -> Result<Crawl, ReadError> {
        let policy = self.ladder.policy();
        let start = parse_url(request.url, policy)?;
        check_host(&start, policy).await?;
        let deadline = Instant::now() + CRAWL_BUDGET;

        let mut notes = Vec::new();
        match &self.cache {
            Some(cache) => notes.extend(cache.sweep().await.err().map(|error| error.to_string())),
            None => notes.push(
                "no cache directory on this system: every page is read again on each call"
                    .to_owned(),
            ),
        }
        // The site crawled: the address asked for, until the first page says where it leads.
        let mut home = start.clone();
        let mut robots = self.robots(&home).await;

        // Each page with how many links away from the first one it was found.
        let mut queue = VecDeque::from([(without_fragment(start.clone()), 0usize)]);
        // Every address ever queued, so that none is queued twice.
        let mut known: HashSet<String> = queue.iter().map(|(page, _)| page.to_string()).collect();
        let mut out_of_scope = 0;
        // Where the pages read actually were, once redirects were followed.
        let mut landed = HashSet::new();
        let mut pages = Vec::new();
        let mut failures = Vec::new();
        let mut left_by_robots = 0;
        let mut attempted = 0;
        let mut out_of_time = false;
        let mut cache_trouble = None;

        while attempted < request.max_pages && !queue.is_empty() {
            if Instant::now() >= deadline {
                out_of_time = true;
                break;
            }
            let room = CRAWL_CONCURRENCY.min(request.max_pages - attempted);
            let batch: Vec<(Url, usize)> = queue.drain(..room.min(queue.len())).collect();
            let first_batch = attempted == 0;
            attempted += batch.len();
            let outcomes = join_all(
                batch
                    .iter()
                    .map(|(page, _)| self.read_page(page, request.start, request.max_age)),
            )
            .await;

            for ((page, depth), outcome) in batch.iter().zip(outcomes) {
                let read = match outcome {
                    Ok(read) => read,
                    // The page asked for is the whole request: its failure is the answer.
                    Err(error) if first_batch => return Err(error),
                    Err(error @ ReadError::Unreadable { .. }) => {
                        failures.push(error.to_string());
                        continue;
                    }
                    Err(error) => {
                        failures.push(format!("{page}: {error}"));
                        continue;
                    }
                };
                if cache_trouble.is_none() {
                    cache_trouble = read.cache_trouble;
                }
                let arrival = without_fragment(read.reading.page_url.clone());
                // The page asked for is kept wherever it lands, and the crawl goes on from
                // there; a link that leaves that site is not kept.
                if first_batch {
                    if arrival.origin() != home.origin() {
                        robots = self.robots(&arrival).await;
                    }
                    home = arrival.clone();
                } else if page_of_site(arrival.as_str(), &home).is_none() {
                    failures.push(format!(
                        "{page}: redirects to another site ({})",
                        read.reading.page_url
                    ));
                    continue;
                } else if &arrival != page {
                    // A link that was allowed may redirect to a page that is not: where it
                    // leads is judged as a link to that page would have been.
                    let new = known.insert(arrival.to_string());
                    if !request.scope.admits(&arrival) {
                        out_of_scope += usize::from(new);
                        continue;
                    }
                    if !robots.allows(&arrival) {
                        left_by_robots += usize::from(new);
                        continue;
                    }
                }
                let arrived_at = arrival.to_string();
                known.insert(arrived_at.clone());
                if !landed.insert(arrived_at) {
                    // A redirect led to a page already read under another address.
                    continue;
                }
                for link in &read.reading.extracted.links {
                    let Some(target) = page_of_site(link, &home).filter(is_a_page) else {
                        continue;
                    };
                    if !known.insert(target.to_string()) {
                        continue;
                    }
                    if !request.scope.admits(&target) || !request.scope.reaches(depth + 1) {
                        out_of_scope += 1;
                    } else if robots.allows(&target) {
                        queue.push_back((target, depth + 1));
                    } else {
                        left_by_robots += 1;
                    }
                }
                pages.push(CrawledPage {
                    reading: read.reading,
                    from_cache: read.from_cache,
                });
            }
        }

        notes.extend(cache_trouble);
        Ok(Crawl {
            host: host_of(&home),
            pages,
            failures,
            left_by_robots,
            not_visited: queue.len(),
            out_of_scope,
            out_of_time,
            notes,
        })
    }

    /// Reads the pages asked for, a few at a time, and answers in the order asked.
    /// A page not started when the time is up is answered with that reason.
    pub async fn read_many(
        &self,
        urls: &[String],
        options: ExtractOptions,
        start: Start,
    ) -> Vec<Result<Reading, String>> {
        let deadline = Instant::now() + CRAWL_BUDGET;
        let mut readings = Vec::with_capacity(urls.len());
        for group in urls.chunks(CRAWL_CONCURRENCY) {
            if Instant::now() >= deadline {
                readings.extend(group.iter().map(|url| {
                    Err(format!(
                        "{url}: not read, the call stopped starting pages after {} s",
                        CRAWL_BUDGET.as_secs()
                    ))
                }));
                continue;
            }
            let read = join_all(
                group
                    .iter()
                    .map(|url| self.ladder.read(url, options, start)),
            )
            .await;
            readings.extend(group.iter().zip(read).map(|(url, outcome)| {
                outcome.map_err(|error| match error {
                    unreadable @ ReadError::Unreadable { .. } => unreadable.to_string(),
                    refusal => format!("{url}: {refusal}"),
                })
            }));
        }
        readings
    }

    async fn read_page(
        &self,
        page: &Url,
        start: Start,
        max_age: Duration,
    ) -> Result<PageRead, ReadError> {
        if let Some(cache) = &self.cache
            && !max_age.is_zero()
            && let Some(reading) = cache.load(page, start, max_age).await
        {
            return Ok(PageRead {
                reading,
                from_cache: true,
                cache_trouble: None,
            });
        }
        let reading = self.ladder.read(page.as_str(), PAGE_OPTIONS, start).await?;
        let cache_trouble = match &self.cache {
            // A doubtful reading is not kept: the next call tries the page again.
            Some(_) if reading.caveat.is_some() => None,
            Some(cache) => cache
                .store(page, start, &reading)
                .await
                .err()
                .map(|error| error.to_string()),
            None => None,
        };
        Ok(PageRead {
            reading,
            from_cache: false,
            cache_trouble,
        })
    }

    /// The site's robots.txt; a site that has none, or whose file cannot be fetched, sets no rule.
    pub async fn robots(&self, site: &Url) -> Robots {
        let Ok(address) = site.join("/robots.txt") else {
            return Robots::allow_all();
        };
        match self.ladder.http().fetch_raw(&address).await {
            // The rules of another site, reached by a redirect, are not the rules of this one.
            Ok((bytes, served_from)) if page_of_site(served_from.as_str(), site).is_some() => {
                Robots::parse(&bytes)
            }
            Ok(_) | Err(_) => Robots::allow_all(),
        }
    }

    async fn read_sitemap(&self, address: &Url) -> Result<sitemap::Sitemap, String> {
        let (bytes, served_from) = self
            .ladder
            .http()
            .fetch_raw(address)
            .await
            .map_err(|error| error.to_string())?;
        if page_of_site(served_from.as_str(), address).is_none() {
            return Err(format!("redirected off the site, to {served_from}"));
        }
        sitemap::parse(&bytes).map_err(|error| error.to_string())
    }
}

pub fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_owned()
}

/// The host a visitor thinks of: `www.example.org` and `example.org` are one site.
fn site_name(url: &Url) -> Option<&str> {
    let host = url.host_str()?;
    Some(host.strip_prefix("www.").unwrap_or(host))
}

pub fn without_fragment(mut url: Url) -> Url {
    url.set_fragment(None);
    url
}

/// The address as a page of `site`: http or https, same site, same port, no fragment.
/// `None` for anything else.
pub fn page_of_site(address: &str, site: &Url) -> Option<Url> {
    let page = Url::parse(address.trim()).ok()?;
    // A port written in one address must be written in the other. Neither has one when
    // both use the port of their scheme: http and https of one host stay one site.
    let belongs = matches!(page.scheme(), "http" | "https")
        && site_name(&page)? == site_name(site)?
        && page.port() == site.port();
    belongs.then(|| without_fragment(page))
}

/// The sitemap addresses that are on the site, and how many are not: those are not fetched.
fn sitemaps_of_site(addresses: &[String], site: &Url) -> (Vec<Url>, usize) {
    let on_site: Vec<Url> = addresses
        .iter()
        .filter_map(|address| page_of_site(address, site))
        .collect();
    let elsewhere = addresses.len() - on_site.len();
    (on_site, elsewhere)
}

/// False for an address whose path ends like a file to download or an asset.
pub fn is_a_page(url: &Url) -> bool {
    let last_segment = url.path().rsplit('/').next().unwrap_or_default();
    match last_segment.rsplit_once('.') {
        Some((_, extension)) => !FILE_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known)),
        None => true,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::fetch::http::test_server;
    use crate::guard::AddressPolicy;

    /// A site that moved: under `127.0.0.1` every address but `/old` redirects to
    /// `/home` under `localhost`, where the site is. Returns the `127.0.0.1` origin.
    /// `/home` links to `/next`, to `/out` and to `/old` on the first host; `/out`
    /// redirects there too.
    pub(crate) async fn spawn_moved_site() -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port is free");
        let port = listener
            .local_addr()
            .expect("the listener has an address")
            .port();
        let page = |title: &str, links: &[String]| {
            let anchors: String = links
                .iter()
                .map(|link| format!("<li><a href=\"{link}\">Go to {link}</a></li>"))
                .collect();
            let paragraph = format!("This is the page called {title}, served by the moved site. ");
            format!(
                "<html><head><title>{title}</title></head><body><h1>{title}</h1><p>{}</p><ul>{anchors}</ul></body></html>",
                paragraph.repeat(12)
            )
        };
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
                    let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    let path = text.split_whitespace().nth(1).unwrap_or("/");
                    let old_host = text.contains("\r\nhost: 127.0.0.1");
                    let old = format!("http://127.0.0.1:{port}/old");
                    let (status, location, body) = match path {
                        "/old" => ("200 OK", None, page("Old", &[])),
                        _ if old_host => (
                            "302 Found",
                            Some(format!("http://localhost:{port}/home")),
                            String::new(),
                        ),
                        "/home" => (
                            "200 OK",
                            None,
                            page("Home", &["/next".to_owned(), "/out".to_owned(), old]),
                        ),
                        "/next" => ("200 OK", None, page("Next", &["/home".to_owned()])),
                        "/out" => ("302 Found", Some(old), String::new()),
                        _ => (
                            "404 Not Found",
                            None,
                            "<html><body>missing</body></html>".to_owned(),
                        ),
                    };
                    let location = location
                        .map(|target| format!("Location: {target}\r\n"))
                        .unwrap_or_default();
                    let reply = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{location}\r\n{body}",
                        body.len()
                    );
                    // The client may hang up first; the test asserts on what it received.
                    let _sent = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn site() -> Url {
        Url::parse("https://www.example.org/guides/").expect("test address parses")
    }

    fn scratch_cache(name: &str) -> (Cache, std::path::PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("deepcrawl-site-test-{}-{name}", std::process::id()));
        // Left over from an earlier run that was interrupted; absent otherwise.
        let _cleared = std::fs::remove_dir_all(&directory);
        (Cache::at(directory.clone()), directory)
    }

    fn loopback_site(cache: Option<Cache>) -> Site {
        let ladder =
            Ladder::request_only(AddressPolicy::PublicAndLoopback).expect("the ladder builds");
        Site::new(Arc::new(ladder), cache)
    }

    fn request(url: &str, max_pages: usize) -> CrawlRequest<'_> {
        CrawlRequest {
            url,
            max_pages,
            start: Start::Request,
            max_age: Duration::from_secs(600),
            scope: &WHOLE_SITE,
        }
    }

    static WHOLE_SITE: Scope = Scope {
        include: Vec::new(),
        exclude: Vec::new(),
        max_depth: None,
    };

    fn scope(include: &[&str], exclude: &[&str], max_depth: Option<usize>) -> Scope {
        let owned = |patterns: &[&str]| -> Vec<String> {
            patterns
                .iter()
                .map(|pattern| (*pattern).to_owned())
                .collect()
        };
        Scope::new(&owned(include), &owned(exclude), max_depth).expect("the patterns are valid")
    }

    #[tokio::test]
    async fn a_crawl_stays_within_the_depth_and_the_patterns_asked_for() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/");
        let site = loopback_site(None);
        let crawl_with = async |scope: Scope| {
            site.crawl(CrawlRequest {
                scope: &scope,
                ..request(&start, 20)
            })
            .await
            .expect("the site is crawled")
        };

        // One link away: the pages the first one links to, not the ones those link to.
        let near = crawl_with(scope(&[], &[], Some(1))).await;
        assert_eq!(paths(&near), ["/site/", "/site/a", "/site/b"]);
        assert_eq!(near.out_of_scope, 2);

        // The page asked for is read whatever the patterns say; its links are filtered.
        let chosen = crawl_with(scope(&["^/site/(a|c)$"], &[], None)).await;
        assert_eq!(paths(&chosen), ["/site/", "/site/a", "/site/c"]);

        let without = crawl_with(scope(&[], &["/b$", "/c"], None)).await;
        assert_eq!(paths(&without), ["/site/", "/site/a"]);

        let alone = crawl_with(scope(&[], &[], Some(0))).await;
        assert_eq!(paths(&alone), ["/site/"]);
    }

    #[test]
    fn patterns_are_looked_for_in_the_path_and_its_query() {
        let page = |address: &str| Url::parse(address).expect("test address parses");
        let blog = scope(&["^/blog/", "page=2"], &["/drafts/"], None);
        assert!(blog.admits(&page("https://example.org/blog/post")));
        assert!(blog.admits(&page("https://example.org/news?page=2")));
        assert!(!blog.admits(&page("https://example.org/blog/drafts/post")));
        assert!(!blog.admits(&page("https://example.org/about")));
        // The host is not part of what is matched.
        assert!(!blog.admits(&page("https://blog.example.org/about")));
        assert!(scope(&[], &[], None).admits(&page("https://example.org/anything")));
    }

    #[test]
    fn patterns_that_cannot_be_used_are_refused_with_their_name() {
        let refused = |include: &[String], exclude: &[String]| {
            Scope::new(include, exclude, None).expect_err("the patterns are refused")
        };
        assert_eq!(
            refused(&["(".to_owned()], &[]),
            "includePaths: \"(\" is not a valid regular expression"
        );
        assert_eq!(
            refused(&[], &[String::new()]),
            "excludePaths: a pattern is between 1 and 200 characters long"
        );
        assert_eq!(
            refused(&vec!["a".to_owned(); MAX_PATTERNS + 1], &[]),
            "includePaths holds 21 patterns, more than the 20 one call takes"
        );
    }

    fn paths(crawl: &Crawl) -> Vec<&str> {
        let mut paths: Vec<&str> = crawl
            .pages
            .iter()
            .map(|page| page.reading.page_url.path())
            .collect();
        paths.sort_unstable();
        paths
    }

    #[test]
    fn only_pages_of_the_same_site_are_kept() {
        let kept = |address: &str| page_of_site(address, &site()).map(String::from);
        assert_eq!(
            kept("https://example.org/a#part"),
            Some("https://example.org/a".to_owned())
        );
        assert_eq!(
            kept("http://www.example.org/a?x=1"),
            Some("http://www.example.org/a?x=1".to_owned())
        );
        assert_eq!(kept("https://blog.example.org/a"), None);
        assert_eq!(kept("https://example.com/a"), None);
        // Another port is another server, whatever the scheme.
        assert_eq!(kept("https://www.example.org:8443/a"), None);
        assert_eq!(kept("http://example.org:8080/a"), None);
        let on_a_port = Url::parse("http://example.org:8080/").expect("test address parses");
        assert!(page_of_site("http://www.example.org:8080/a", &on_a_port).is_some());
        assert_eq!(page_of_site("http://example.org/a", &on_a_port), None);
        assert_eq!(page_of_site("http://example.org:8081/a", &on_a_port), None);
        assert_eq!(kept("mailto:hello@example.org"), None);
        assert_eq!(kept("not an address"), None);
    }

    #[test]
    fn sitemaps_on_another_site_are_left_out() {
        let addresses = [
            "https://example.org/sitemap.xml",
            "https://cdn.example.net/sitemap.xml",
            "http://www.example.org/news.xml",
            "https://example.org:8443/sitemap.xml",
            "http://169.254.169.254/latest/meta-data/",
            "not an address",
        ]
        .map(str::to_owned);
        let (on_site, elsewhere) = sitemaps_of_site(&addresses, &site());
        let on_site: Vec<&str> = on_site.iter().map(Url::as_str).collect();
        assert_eq!(
            on_site,
            [
                "https://example.org/sitemap.xml",
                "http://www.example.org/news.xml"
            ]
        );
        assert_eq!(elsewhere, 4);
    }

    #[tokio::test]
    async fn a_map_does_not_fetch_a_sitemap_declared_on_another_site() {
        let origin = test_server::spawn().await;
        // Under this name, the robots.txt of the server declares a sitemap on another host.
        let start = format!("{}/site/", origin.replace("127.0.0.1", "localhost"));
        let map = loopback_site(None)
            .map(&start, 200, &WHOLE_SITE)
            .await
            .expect("the site is mapped");
        assert_eq!(map.sitemap_files, 0, "{:?}", map.notes);
        assert_eq!(map.from_sitemaps, 0);
        assert!(
            map.notes
                .contains(&"1 sitemap addresses are not on the site and were not read".to_owned()),
            "{:?}",
            map.notes
        );
        assert!(
            map.urls
                .iter()
                .all(|url| url.starts_with("http://localhost:")),
            "{:?}",
            map.urls
        );
    }

    #[tokio::test]
    async fn a_crawl_goes_on_from_where_its_first_page_was_redirected() {
        let asked = spawn_moved_site().await;
        let moved = asked.replace("127.0.0.1", "localhost");
        let crawl = loopback_site(None)
            .crawl(request(&asked, 20))
            .await
            .expect("the site is crawled");

        assert_eq!(crawl.host, "localhost");
        let mut read: Vec<&str> = crawl
            .pages
            .iter()
            .map(|page| page.reading.page_url.as_str())
            .collect();
        read.sort_unstable();
        assert_eq!(read, [format!("{moved}/home"), format!("{moved}/next")]);
        // The host first asked is no longer the site: its page is not read, and a
        // redirect back to it is refused.
        assert_eq!(
            crawl.failures,
            [format!(
                "{moved}/out: redirects to another site ({asked}/old)"
            )]
        );
    }

    #[tokio::test]
    async fn a_map_lists_the_site_its_address_was_redirected_to() {
        let asked = spawn_moved_site().await;
        let moved = asked.replace("127.0.0.1", "localhost");
        let map = loopback_site(None)
            .map(&asked, 200, &WHOLE_SITE)
            .await
            .expect("the site is mapped");
        assert_eq!(map.host, "localhost");
        assert_eq!(
            map.urls,
            [
                format!("{moved}/next"),
                format!("{moved}/out"),
                format!("{moved}/home")
            ]
        );
    }

    #[test]
    fn files_are_not_pages() {
        let page = |path: &str| {
            is_a_page(&Url::parse(&format!("https://example.org{path}")).expect("it parses"))
        };
        assert!(page("/"));
        assert!(page("/guides/tides"));
        assert!(page("/guides/tides.html"));
        assert!(page("/v1.2/notes"));
        assert!(!page("/manual.PDF"));
        assert!(!page("/assets/app.js?v=3"));
    }

    #[tokio::test]
    async fn a_crawl_follows_the_links_of_the_site_and_obeys_robots() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/");
        let crawl = loopback_site(None)
            .crawl(request(&start, 20))
            .await
            .expect("the site is crawled");

        assert_eq!(paths(&crawl), ["/site/", "/site/a", "/site/b", "/site/c"]);
        assert_eq!(crawl.left_by_robots, 1, "the private page is left alone");
        assert_eq!(crawl.failures.len(), 2, "{:?}", crawl.failures);
        assert!(
            crawl.failures[0].contains("/site/gone"),
            "{:?}",
            crawl.failures
        );
        assert!(
            crawl.failures[0].contains("HTTP 404"),
            "{:?}",
            crawl.failures
        );
        assert!(
            crawl.failures[1].contains("/site/away: redirects to another site (http://localhost:"),
            "{:?}",
            crawl.failures
        );
        assert_eq!(crawl.not_visited, 0);
        assert!(!crawl.out_of_time);
        assert!(crawl.pages.iter().all(|page| !page.from_cache));
    }

    #[tokio::test]
    async fn a_redirect_to_a_page_left_out_is_not_kept() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/hop/");
        let mut asked = request(&start, 20);
        let drafts = scope(&[], &["/drafts/"], None);
        asked.scope = &drafts;
        let crawl = loopback_site(None)
            .crawl(asked)
            .await
            .expect("the site is crawled");

        // /hop/door leads to a page robots.txt disallows, /hop/side to one the pattern leaves out.
        assert_eq!(paths(&crawl), ["/hop/", "/hop/plain"]);
        assert_eq!(crawl.left_by_robots, 1);
        assert_eq!(crawl.out_of_scope, 1);
        assert!(crawl.failures.is_empty(), "{:?}", crawl.failures);
        assert_eq!(
            crawl.not_visited, 0,
            "the links of a page left out are not followed"
        );
    }

    #[tokio::test]
    async fn a_crawl_stops_at_the_page_limit_and_says_what_is_left() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/");
        let crawl = loopback_site(None)
            .crawl(request(&start, 2))
            .await
            .expect("the site is crawled");
        assert_eq!(paths(&crawl), ["/site/", "/site/a"]);
        assert_eq!(
            crawl.not_visited, 2,
            "pages B and C were found and not read"
        );
    }

    #[tokio::test]
    async fn a_second_crawl_reads_from_the_cache() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/");
        let (cache, directory) = scratch_cache("second-crawl");
        let site = loopback_site(Some(cache));

        let first = site
            .crawl(request(&start, 20))
            .await
            .expect("the site is crawled");
        assert!(first.pages.iter().all(|page| !page.from_cache));
        assert!(first.notes.is_empty(), "{:?}", first.notes);

        let second = site
            .crawl(request(&start, 20))
            .await
            .expect("the site is crawled again");
        assert_eq!(paths(&second), paths(&first));
        assert!(second.pages.iter().all(|page| page.from_cache));

        let fresh = site
            .crawl(CrawlRequest {
                max_age: Duration::ZERO,
                ..request(&start, 20)
            })
            .await
            .expect("the site is crawled afresh");
        assert!(fresh.pages.iter().all(|page| !page.from_cache));
        std::fs::remove_dir_all(directory).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_crawl_whose_first_page_fails_is_an_error() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/gone");
        let error = loopback_site(None)
            .crawl(request(&start, 20))
            .await
            .expect_err("the page does not exist");
        assert!(error.to_string().contains("HTTP 404"), "{error}");
    }

    #[tokio::test]
    async fn a_map_lists_the_sitemaps_and_the_links_of_the_page() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/");
        let map = loopback_site(None)
            .map(&start, 200, &WHOLE_SITE)
            .await
            .expect("the site is mapped");

        assert_eq!(map.sitemap_files, 2, "the index and the compressed file");
        assert_eq!(map.from_sitemaps, 3, "the page of another site is dropped");
        assert_eq!(
            map.from_links, 3,
            "/site/a is already known from the sitemap"
        );
        assert_eq!(map.found, 6);
        assert_eq!(
            map.urls,
            [
                format!("{origin}/site/"),
                format!("{origin}/site/a"),
                format!("{origin}/site/listed?x=1&y=2"),
                format!("{origin}/site/b"),
                format!("{origin}/site/private/secret"),
                format!("{origin}/site/manual.pdf"),
            ]
        );
        assert!(map.notes.is_empty(), "{:?}", map.notes);
    }

    #[tokio::test]
    async fn without_a_sitemap_the_links_of_the_site_are_followed() {
        let origin = test_server::spawn().await;
        let start = Url::parse(&format!("{origin}/site/")).expect("test address parses");
        let site = loopback_site(None);
        let robots = site.robots(&start).await;
        let mut collected = Collected {
            site: &start,
            scope: &WHOLE_SITE,
            limit: 200,
            urls: Vec::new(),
            seen: HashSet::new(),
            out_of_scope: HashSet::new(),
        };
        collected.add(start.as_str());
        let first_links = [
            "/site/a",
            "/site/b",
            "/site/private/secret",
            "/site/manual.pdf",
        ];
        let waiting: VecDeque<(Url, usize)> = first_links
            .iter()
            .filter_map(|path| collected.add(&format!("{origin}{path}")))
            .map(|page| (page, 1))
            .collect();

        let walk = site
            .walk(
                waiting,
                &robots,
                &mut collected,
                Instant::now() + MAP_BUDGET,
            )
            .await;

        assert_eq!(
            walk.pages_read, 3,
            "a, b and c: not the private page, not the file"
        );
        assert_eq!(walk.pages_unread, 1, "/site/gone answers 404");
        assert!(!walk.cut_short);
        let found: Vec<&str> = collected.urls[first_links.len() + 1..]
            .iter()
            .map(|address| address.trim_start_matches(origin.as_str()))
            .collect();
        assert_eq!(
            found,
            ["/site/c", "/site/gone", "/site/away"],
            "/site/away is linked from a page two links away: listed, and not read"
        );
        assert_eq!(walk.found, found.len());
    }

    #[tokio::test]
    async fn following_links_stops_once_enough_pages_are_listed() {
        let origin = test_server::spawn().await;
        let start = Url::parse(&format!("{origin}/site/")).expect("test address parses");
        let site = loopback_site(None);
        let mut collected = Collected {
            site: &start,
            scope: &WHOLE_SITE,
            limit: 1,
            urls: Vec::new(),
            seen: HashSet::new(),
            out_of_scope: HashSet::new(),
        };
        let waiting: VecDeque<(Url, usize)> = collected
            .add(&format!("{origin}/site/a"))
            .map(|page| (page, 1))
            .into_iter()
            .collect();
        let walk = site
            .walk(
                waiting,
                &Robots::allow_all(),
                &mut collected,
                Instant::now() + MAP_BUDGET,
            )
            .await;
        assert_eq!(walk.pages_read, 0);
        assert!(!walk.cut_short);
    }

    #[tokio::test]
    async fn a_map_lists_no_more_than_asked_and_counts_the_rest() {
        let origin = test_server::spawn().await;
        let start = format!("{origin}/site/");
        let map = loopback_site(None)
            .map(&start, 2, &WHOLE_SITE)
            .await
            .expect("the site is mapped");
        assert_eq!(map.urls.len(), 2);
        assert_eq!(map.found, 6);
    }

    #[tokio::test]
    async fn a_sitemap_served_from_another_site_is_not_read() {
        let old_origin = spawn_moved_site().await;
        let ladder =
            Ladder::request_only(AddressPolicy::PublicAndLoopback).expect("the ladder builds");
        let site = Site::new(Arc::new(ladder), None);
        let sitemap =
            Url::parse(&format!("{old_origin}/sitemap.xml")).expect("test address parses");
        let refusal = site
            .read_sitemap(&sitemap)
            .await
            .expect_err("the address redirects to another host");
        assert!(
            refusal.starts_with("redirected off the site, to http://localhost"),
            "got {refusal}"
        );
    }

    #[tokio::test]
    async fn local_addresses_are_refused_by_both_tools() {
        let site = Site::new(Arc::new(Ladder::new().expect("the ladder builds")), None);
        for refused in ["http://127.0.0.1:5173/", "http://localhost:5173/"] {
            assert!(matches!(
                site.map(refused, 10, &WHOLE_SITE).await,
                Err(ReadError::Guard(_))
            ));
            assert!(matches!(
                site.crawl(request(refused, 5)).await,
                Err(ReadError::Guard(_))
            ));
        }
    }
}
