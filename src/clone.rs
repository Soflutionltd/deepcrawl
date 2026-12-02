//! Copies pages to disk with what they need to display offline: stylesheets, scripts,
//! images, fonts. Addresses in the HTML and the CSS are rewritten to the local files.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dom_smoothie::dom_query::Document;
use futures::future::join_all;
use regex::{Captures, Regex};
use sha2::{Digest, Sha256};
use url::Url;

use crate::extract::ExtractOptions;
use crate::fetch::ladder::{ReadError, Start};
use crate::guard::{check_host, parse_url};
use crate::site::{Site, is_a_page, page_of_site, without_fragment};

/// Pages of one site read at the same time.
const PAGE_CONCURRENCY: usize = 4;
/// Files downloaded at the same time.
const ASSET_CONCURRENCY: usize = 6;
/// A clone stops downloading after this long, so the call returns before a client gives up on it.
pub const CLONE_BUDGET: Duration = Duration::from_secs(150);
const MAX_ASSETS: usize = 1500;
const MAX_ASSET_BYTES: u64 = 30 * 1024 * 1024;
const MAX_SEGMENT_LENGTH: usize = 100;
/// Left in a folder a clone was written to: a later clone may write there again.
const MARKER: &str = ".deepcrawl-clone";
const MARKER_TEXT: &str =
    "Written by deepcrawl_clone: a later clone may replace the files of this folder.\n";
/// Links are only read to decide where to go next; the page itself is kept as HTML.
const PAGE_OPTIONS: ExtractOptions = ExtractOptions {
    main_content_only: false,
    include_links: true,
    include_images: false,
};

static CSS_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)url\(\s*(?:"([^"]*)"|'([^']*)'|([^'"()\s]+))\s*\)"#)
        .expect("the url() pattern is valid")
});
static CSS_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)@import\s+(?:"([^"]+)"|'([^']+)')"#).expect("the @import pattern is valid")
});

/// Where an address was found decides what is done with the file behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Downloaded, then read for the files it refers to in turn.
    Stylesheet,
    /// Downloaded as it is.
    File,
    /// Another page: a local link when that page was cloned too.
    Page,
}

/// Elements that refer to a file or a page, the attribute holding the address, and its kind.
const REFERENCES: [(&str, &str, Kind); 13] = [
    ("link[rel~='stylesheet'][href]", "href", Kind::Stylesheet),
    ("link[rel~='icon'][href]", "href", Kind::File),
    ("link[rel~='apple-touch-icon'][href]", "href", Kind::File),
    ("link[rel~='preload'][href]", "href", Kind::File),
    ("link[rel~='modulepreload'][href]", "href", Kind::File),
    ("script[src]", "src", Kind::File),
    ("img[src]", "src", Kind::File),
    ("img[data-src]", "data-src", Kind::File),
    ("source[src]", "src", Kind::File),
    ("video[src]", "src", Kind::File),
    ("audio[src]", "src", Kind::File),
    ("video[poster]", "poster", Kind::File),
    ("a[href]", "href", Kind::Page),
];

#[derive(Debug, thiserror::Error)]
pub enum CloneError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("{path} could not be written: {reason}")]
    Write { path: String, reason: String },
    #[error("{path} cannot receive a clone, nothing was fetched: {reason}")]
    Folder { path: String, reason: String },
}

#[derive(Debug, Clone, Copy)]
pub struct CloneRequest<'a> {
    pub url: &'a str,
    pub output: &'a Path,
    /// How many links away from the first page the clone goes; 0 copies that page alone.
    pub depth: usize,
    pub max_pages: usize,
    pub start: Start,
}

#[derive(Debug)]
pub struct CloneReport {
    pub output: PathBuf,
    /// The first page, the one to open.
    pub entry: PathBuf,
    pub pages: usize,
    pub assets_downloaded: usize,
    /// Files already on disk from an earlier clone into the same folder.
    pub assets_reused: usize,
    pub bytes: u64,
    /// Paths written, relative to the output folder.
    pub files: Vec<String>,
    pub failures: Vec<String>,
    pub left_by_robots: usize,
    /// Files found and not downloaded: the time or the file limit was reached first.
    pub assets_left: usize,
    pub out_of_time: bool,
}

struct ClonedPage {
    address: Url,
    html: String,
    file: PathBuf,
}

/// The files of a clone: where each address went, and what happened on the way.
struct Store<'a> {
    site: &'a Site,
    output: &'a Path,
    /// Address without fragment to local path; `None` once a download failed.
    files: HashMap<String, Option<PathBuf>>,
    written: Vec<String>,
    failures: Vec<String>,
    downloaded: usize,
    reused: usize,
    bytes: u64,
}

enum Fetched {
    Downloaded(Vec<u8>),
    AlreadyThere,
    Failed(String),
}

pub async fn clone_site(site: &Site, request: CloneRequest<'_>) -> Result<CloneReport, CloneError> {
    let ladder = site.ladder();
    let policy = ladder.policy();
    let start = parse_url(request.url, policy).map_err(ReadError::from)?;
    check_host(&start, policy).await.map_err(ReadError::from)?;
    // Before the first request: a folder that is refused costs the site nothing.
    let folder = prepare_folder(request.output)
        .await
        .map_err(|reason| CloneError::Folder {
            path: request.output.display().to_string(),
            reason,
        })?;
    let deadline = Instant::now() + CLONE_BUDGET;
    // The site cloned: the address asked for, until the first page says where it leads.
    let mut home = start.clone();
    let mut robots = site.robots(&home).await;

    // Pages first: which ones exist decides which links can be made local.
    let mut queue = VecDeque::from([(without_fragment(start.clone()), 0)]);
    let mut known: HashSet<String> = queue.iter().map(|(page, _)| page.to_string()).collect();
    let mut page_files: HashMap<String, PathBuf> = HashMap::new();
    let mut pages: Vec<ClonedPage> = Vec::new();
    let mut failures = Vec::new();
    let mut left_by_robots = 0;
    let mut attempted = 0;
    while attempted < request.max_pages && !queue.is_empty() && Instant::now() < deadline {
        let room = PAGE_CONCURRENCY.min(request.max_pages - attempted);
        let batch: Vec<(Url, usize)> = queue.drain(..room.min(queue.len())).collect();
        let first_batch = attempted == 0;
        attempted += batch.len();
        let outcomes =
            join_all(batch.iter().map(|(page, _)| {
                ladder.read_with_html(page.as_str(), PAGE_OPTIONS, request.start)
            }))
            .await;
        for ((asked, depth), outcome) in batch.iter().zip(outcomes) {
            let (reading, html) = match outcome {
                Ok(read) => read,
                // The page asked for is the whole request: its failure is the answer.
                Err(error) if first_batch => return Err(error.into()),
                Err(error @ ReadError::Unreadable { .. }) => {
                    failures.push(error.to_string());
                    continue;
                }
                Err(error) => {
                    failures.push(format!("{asked}: {error}"));
                    continue;
                }
            };
            let address = without_fragment(reading.page_url.clone());
            // The page asked for is kept wherever it lands, and the clone goes on from
            // there; a link that leaves that site is not kept.
            if first_batch {
                if address.origin() != home.origin() {
                    robots = site.robots(&address).await;
                }
                home = address.clone();
            } else if page_of_site(address.as_str(), &home).is_none() {
                failures.push(format!("{asked}: redirects to another site ({address})"));
                continue;
            } else if &address != asked && !robots.allows(&address) {
                // A link that was allowed may redirect to a page robots.txt disallows.
                left_by_robots += usize::from(known.insert(address.to_string()));
                continue;
            }
            let file = local_path(&address, Kind::Page);
            page_files.insert(asked.to_string(), file.clone());
            if page_files
                .insert(address.to_string(), file.clone())
                .is_some()
                && asked != &address
            {
                // A redirect led to a page already copied under another address.
                continue;
            }
            known.insert(address.to_string());
            if *depth < request.depth {
                for link in &reading.extracted.links {
                    let Some(target) = page_of_site(link, &home).filter(is_a_page) else {
                        continue;
                    };
                    if !known.insert(target.to_string()) {
                        continue;
                    }
                    if robots.allows(&target) {
                        queue.push_back((target, depth + 1));
                    } else {
                        left_by_robots += 1;
                    }
                }
            }
            pages.push(ClonedPage {
                address,
                html,
                file,
            });
        }
    }

    // Then everything those pages need.
    let mut wanted = VecDeque::new();
    for page in &pages {
        walk(&page.html, &page.address, &mut |address, kind| {
            if kind != Kind::Page {
                wanted.push_back((without_fragment(address.clone()), kind));
            }
            None
        });
    }
    let mut store = Store {
        site,
        output: &folder,
        files: HashMap::new(),
        written: Vec::new(),
        failures,
        downloaded: 0,
        reused: 0,
        bytes: 0,
    };
    let assets_left = store.fetch_all(wanted, deadline).await;

    // Last, the pages themselves, pointing at the local files.
    let mut pages_written = 0;
    for (index, page) in pages.iter().enumerate() {
        let rewritten = walk(&page.html, &page.address, &mut |address, kind| {
            let target = without_fragment(address.clone()).to_string();
            let local = match kind {
                Kind::Page => page_files.get(&target),
                Kind::Stylesheet | Kind::File => store.files.get(&target).and_then(Option::as_ref),
            }?;
            let link = relative_link(&page.file, local);
            Some(match address.fragment() {
                Some(fragment) => format!("{link}#{fragment}"),
                None => link,
            })
        });
        match store.write(&page.file, rewritten.as_bytes()).await {
            Ok(()) => pages_written += 1,
            // The page asked for is the whole request: without it there is no clone.
            Err(reason) if index == 0 => {
                return Err(CloneError::Write {
                    path: request.output.join(&page.file).display().to_string(),
                    reason,
                });
            }
            Err(reason) => store.failures.push(format!("{}: {reason}", page.address)),
        }
    }

    let entry = pages
        .first()
        .map(|page| request.output.join(&page.file))
        .unwrap_or_else(|| request.output.to_path_buf());
    Ok(CloneReport {
        output: request.output.to_path_buf(),
        entry,
        pages: pages_written,
        assets_downloaded: store.downloaded,
        assets_reused: store.reused,
        bytes: store.bytes,
        files: store.written,
        failures: store.failures,
        left_by_robots,
        assets_left,
        out_of_time: Instant::now() >= deadline,
    })
}

impl Store<'_> {
    /// Downloads the files asked for and those their stylesheets ask for in turn.
    /// Returns how many were left when the time or the file limit was reached.
    async fn fetch_all(&mut self, mut wanted: VecDeque<(Url, Kind)>, deadline: Instant) -> usize {
        // Stylesheets are written last: their addresses can only be rewritten once the
        // files they refer to have a place.
        let mut stylesheets: Vec<(Url, PathBuf, String)> = Vec::new();
        loop {
            let mut batch = Vec::new();
            while batch.len() < ASSET_CONCURRENCY {
                let Some((address, kind)) = wanted.pop_front() else {
                    break;
                };
                if self.files.contains_key(address.as_str()) {
                    continue;
                }
                self.files.insert(address.to_string(), None);
                batch.push((address, kind));
            }
            if batch.is_empty() {
                break;
            }
            let outcomes = join_all(
                batch
                    .iter()
                    .map(|(address, kind)| self.fetch(address, *kind)),
            )
            .await;
            for ((address, kind), outcome) in batch.into_iter().zip(outcomes) {
                let file = local_path(&address, kind);
                match outcome {
                    Fetched::Failed(reason) => self.failures.push(format!("{address}: {reason}")),
                    Fetched::AlreadyThere => {
                        self.reused += 1;
                        self.files.insert(address.to_string(), Some(file));
                    }
                    Fetched::Downloaded(bytes) if kind == Kind::Stylesheet => {
                        let css = String::from_utf8_lossy(&bytes).into_owned();
                        rewrite_css(&css, &address, &mut |reference, kind| {
                            wanted.push_back((without_fragment(reference.clone()), kind));
                            None
                        });
                        self.files.insert(address.to_string(), Some(file.clone()));
                        stylesheets.push((address, file, css));
                    }
                    Fetched::Downloaded(bytes) => match self.write(&file, &bytes).await {
                        Ok(()) => {
                            self.downloaded += 1;
                            self.files.insert(address.to_string(), Some(file));
                        }
                        // Left without a local path: the pages keep pointing at the site.
                        Err(reason) => self.failures.push(format!("{address}: {reason}")),
                    },
                }
            }
            if Instant::now() >= deadline || self.files.len() >= MAX_ASSETS {
                break;
            }
        }

        for (address, file, css) in stylesheets {
            let rewritten = rewrite_css(&css, &address, &mut |reference, _| {
                let target = without_fragment(reference.clone()).to_string();
                let local = self.files.get(&target).and_then(Option::as_ref)?;
                Some(relative_link(&file, local))
            });
            match self.write(&file, rewritten.as_bytes()).await {
                Ok(()) => self.downloaded += 1,
                Err(reason) => {
                    self.files.insert(address.to_string(), None);
                    self.failures.push(format!("{address}: {reason}"));
                }
            }
        }
        let left: HashSet<&str> = wanted
            .iter()
            .map(|(address, _)| address.as_str())
            .filter(|address| !self.files.contains_key(*address))
            .collect();
        left.len()
    }

    async fn fetch(&self, address: &Url, kind: Kind) -> Fetched {
        // A stylesheet is always read again: what it refers to has to be known.
        if kind == Kind::File {
            let file = self.output.join(local_path(address, kind));
            if tokio::fs::try_exists(&file).await.unwrap_or(false) {
                return Fetched::AlreadyThere;
            }
        }
        // A file larger than the limit is dropped while it downloads, and listed as not copied.
        match self
            .site
            .ladder()
            .http()
            .fetch_file(address, MAX_ASSET_BYTES)
            .await
        {
            Ok(bytes) => Fetched::Downloaded(bytes),
            Err(error) => Fetched::Failed(error.to_string()),
        }
    }

    /// Writes one file of the clone, and says why when it cannot.
    ///
    /// The path is walked folder by folder below the output folder, which
    /// [`prepare_folder`] checked, and nothing is written through a symbolic link: a link
    /// already there, whoever put it, would otherwise send the file anywhere on the disk.
    async fn write(&mut self, file: &Path, bytes: &[u8]) -> Result<(), String> {
        let mut current = self.output.to_path_buf();
        let parts: Vec<Component<'_>> = file.components().collect();
        for (index, part) in parts.iter().enumerate() {
            current.push(part);
            let is_the_file = index + 1 == parts.len();
            match tokio::fs::symlink_metadata(&current).await {
                Ok(found) if found.is_symlink() => {
                    return Err(format!(
                        "{} is a symbolic link: nothing is written through it",
                        current.display()
                    ));
                }
                Ok(found) if found.is_dir() == is_the_file => {
                    let obstacle = if is_the_file { "folder" } else { "file" };
                    return Err(format!(
                        "a {obstacle} is in the way at {}",
                        current.display()
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if !is_the_file {
                        tokio::fs::create_dir(&current)
                            .await
                            .map_err(|error| format!("{}: {error}", current.display()))?;
                    }
                }
                Err(error) => return Err(format!("{}: {error}", current.display())),
            }
        }
        tokio::fs::write(&current, bytes)
            .await
            .map_err(|error| format!("{}: {error}", current.display()))?;
        self.bytes += bytes.len() as u64;
        self.written.push(slashed(file));
        Ok(())
    }
}

/// Checks that a clone may be written to the folder, creates it when it is missing and
/// leaves the marker in it. Returns the folder with the symbolic links of its parents
/// followed: the place the files are written to.
///
/// Accepted: a folder that does not exist yet, an empty one, or one that holds the
/// marker of an earlier clone. Any other holds files of the user that a clone would
/// replace. The folder itself is never a symbolic link.
async fn prepare_folder(output: &Path) -> Result<PathBuf, String> {
    let plain = output
        .components()
        .all(|part| !matches!(part, Component::ParentDir));
    if !output.is_absolute() || !plain {
        return Err("give an absolute path without \"..\"".to_owned());
    }
    // The part of the path that exists, and the folders to create below it.
    let mut missing = Vec::new();
    let mut existing = output;
    loop {
        match tokio::fs::symlink_metadata(existing).await {
            Ok(found) if existing == output && found.is_symlink() => {
                return Err(
                    "it is a symbolic link, the files would go somewhere else: give the folder itself"
                        .to_owned(),
                );
            }
            Ok(found) if existing == output && !found.is_dir() => {
                return Err("it is a file, not a folder".to_owned());
            }
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else {
                    return Err(format!("{}: {error}", existing.display()));
                };
                missing.push(name);
                existing = parent;
            }
            Err(error) => return Err(format!("{}: {error}", existing.display())),
        }
    }
    // Links in the part that exists are the user's own layout and are followed once,
    // here. Nothing created below it can be one: a link that appears there meanwhile
    // makes the folder land somewhere else than expected, and is refused.
    let mut expected = tokio::fs::canonicalize(existing)
        .await
        .map_err(|error| format!("{}: {error}", existing.display()))?;
    for name in missing.into_iter().rev() {
        expected.push(name);
        tokio::fs::create_dir(&expected)
            .await
            .map_err(|error| format!("{}: {error}", expected.display()))?;
    }
    let folder = tokio::fs::canonicalize(output)
        .await
        .map_err(|error| format!("{}: {error}", output.display()))?;
    if folder != expected {
        return Err(format!(
            "a symbolic link on the way leads to {} instead of {}",
            folder.display(),
            expected.display()
        ));
    }

    let marker = folder.join(MARKER);
    match tokio::fs::symlink_metadata(&marker).await {
        Ok(found) if found.is_file() => {}
        Ok(_) => return Err(format!("its {MARKER} is not a plain file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let holds_something = tokio::fs::read_dir(&folder)
                .await
                .map_err(|error| format!("{}: {error}", folder.display()))?
                .next_entry()
                .await
                .map_err(|error| format!("{}: {error}", folder.display()))?
                .is_some();
            if holds_something {
                return Err(format!(
                    "it already holds files and was not created by a clone (no {MARKER} file in it). \
                     Give a folder that does not exist yet, an empty one, or the folder of an earlier clone"
                ));
            }
            tokio::fs::write(&marker, MARKER_TEXT)
                .await
                .map_err(|error| format!("{}: {error}", marker.display()))?;
        }
        Err(error) => return Err(format!("{}: {error}", marker.display())),
    }
    Ok(folder)
}

/// Goes through every address a page refers to. `visit` is given each one with its kind
/// and answers with what to write in its place; without an answer the absolute address
/// is written, so that what was not copied still loads from the site. Returns the page.
fn walk(html: &str, page: &Url, visit: &mut dyn FnMut(&Url, Kind) -> Option<String>) -> String {
    let document = Document::from(html);
    // Relative addresses are read against the page's <base> when it has one. The element
    // is then dropped: it would send every local address written below back to the site.
    let declared_base = document
        .select("base[href]")
        .first()
        .attr("href")
        .and_then(|href| page.join(href.trim()).ok());
    let page = declared_base.as_ref().unwrap_or(page);
    document.select("base").remove();

    for (selector, attribute, kind) in REFERENCES {
        for node in document.select(selector).nodes() {
            let Some(address) = node.attr(attribute).and_then(|raw| resolve(&raw, page)) else {
                continue;
            };
            let replacement = visit(&address, kind).unwrap_or_else(|| address.to_string());
            node.set_attr(attribute, &replacement);
            if kind != Kind::Page {
                // The digest of a stylesheet no longer matches once its addresses are rewritten.
                node.remove_attr("integrity");
            }
        }
    }
    for node in document.select("img[srcset], source[srcset]").nodes() {
        if let Some(candidates) = node.attr("srcset") {
            node.set_attr("srcset", &rewrite_srcset(&candidates, page, visit));
        }
    }
    for node in document.select("[style]").nodes() {
        if let Some(style) = node.attr("style").filter(|style| style.contains("url(")) {
            node.set_attr("style", &rewrite_css(&style, page, visit));
        }
    }
    for node in document.select("style").nodes() {
        let css = node.text();
        if css.contains("url(") || css.contains("@import") {
            node.set_text(rewrite_css(&css, page, visit));
        }
    }
    document.html().to_string()
}

/// Rewrites the addresses of a `srcset`; one holding inline data is left as it is,
/// since its commas are not separators.
fn rewrite_srcset(
    candidates: &str,
    page: &Url,
    visit: &mut dyn FnMut(&Url, Kind) -> Option<String>,
) -> String {
    if candidates.contains("data:") {
        return candidates.to_owned();
    }
    candidates
        .split(',')
        .map(|candidate| {
            let candidate = candidate.trim();
            let (address, descriptor) = candidate
                .split_once(char::is_whitespace)
                .unwrap_or((candidate, ""));
            let Some(resolved) = resolve(address, page) else {
                return candidate.to_owned();
            };
            let replacement = visit(&resolved, Kind::File).unwrap_or_else(|| resolved.to_string());
            format!("{replacement} {}", descriptor.trim())
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Rewrites the `url(...)` and `@import "..."` addresses of a stylesheet, as [`walk`] does for a page.
fn rewrite_css(
    css: &str,
    base: &Url,
    visit: &mut dyn FnMut(&Url, Kind) -> Option<String>,
) -> String {
    let imported = CSS_IMPORT.replace_all(css, |found: &Captures<'_>| {
        let raw = found
            .get(1)
            .or_else(|| found.get(2))
            .map_or("", |m| m.as_str());
        match resolve(raw, base) {
            Some(address) => {
                let replacement =
                    visit(&address, Kind::Stylesheet).unwrap_or_else(|| address.to_string());
                format!("@import \"{replacement}\"")
            }
            None => found[0].to_owned(),
        }
    });
    CSS_URL
        .replace_all(&imported, |found: &Captures<'_>| {
            let raw = found
                .get(1)
                .or_else(|| found.get(2))
                .or_else(|| found.get(3))
                .map_or("", |m| m.as_str());
            match resolve(raw, base) {
                Some(address) => {
                    let kind = if address.path().to_ascii_lowercase().ends_with(".css") {
                        Kind::Stylesheet
                    } else {
                        Kind::File
                    };
                    let replacement = visit(&address, kind).unwrap_or_else(|| address.to_string());
                    format!("url(\"{replacement}\")")
                }
                None => found[0].to_owned(),
            }
        })
        .into_owned()
}

/// The absolute http(s) address a reference points to; inline data, anchors and other schemes have none.
fn resolve(reference: &str, base: &Url) -> Option<Url> {
    let reference = reference.trim();
    if reference.is_empty() || reference.starts_with('#') || reference.starts_with("data:") {
        return None;
    }
    let resolved = base.join(reference).ok()?;
    matches!(resolved.scheme(), "http" | "https").then_some(resolved)
}

/// Where the file behind an address goes, relative to the output folder: one folder
/// per host, then the path of the address. Only harmless characters are kept, so the
/// result cannot leave the output folder.
fn local_path(address: &Url, kind: Kind) -> PathBuf {
    let mut host = safe_segment(address.host_str().unwrap_or("unknown-host"));
    if let Some(port) = address.port() {
        host.push_str(&format!("_{port}"));
    }
    let mut segments: Vec<String> = address
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|segment| !segment.is_empty())
        .map(safe_segment)
        .collect();
    let names_a_file =
        !address.path().ends_with('/') && segments.last().is_some_and(|last| last.contains('.'));
    match kind {
        Kind::Page => {
            if names_a_file {
                if let Some(last) = segments.last_mut()
                    && !last.ends_with(".html")
                    && !last.ends_with(".htm")
                {
                    last.push_str(".html");
                }
            } else {
                segments.push("index.html".to_owned());
            }
        }
        Kind::Stylesheet | Kind::File => {
            if segments.is_empty() || address.path().ends_with('/') {
                segments.push("index".to_owned());
            }
        }
    }
    if let (Some(query), Some(last)) = (address.query(), segments.last_mut()) {
        // Two addresses that differ by their query are two files.
        let digest = hex::encode(Sha256::digest(query.as_bytes()));
        let mark = &digest[..8];
        *last = match last.rsplit_once('.') {
            Some((stem, extension)) => format!("{stem}_{mark}.{extension}"),
            None => format!("{last}_{mark}"),
        };
    }
    let mut path = PathBuf::from(host);
    path.extend(segments);
    path
}

fn safe_segment(segment: &str) -> String {
    let mut safe: String = segment
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '~') {
                character
            } else {
                '_'
            }
        })
        .take(MAX_SEGMENT_LENGTH)
        .collect();
    if safe.is_empty() || safe.chars().all(|character| character == '.') {
        safe = "_".to_owned();
    }
    safe
}

/// The link to write in the file `from` to reach the file `to`, both relative to the output folder.
fn relative_link(from: &Path, to: &Path) -> String {
    let folder: Vec<Component<'_>> = from
        .parent()
        .map(|p| p.components().collect())
        .unwrap_or_default();
    let target: Vec<Component<'_>> = to.components().collect();
    let shared = folder
        .iter()
        .zip(target.iter().take(target.len().saturating_sub(1)))
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts: Vec<String> = vec!["..".to_owned(); folder.len() - shared];
    parts.extend(
        target[shared..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

fn slashed(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::fetch::http::test_server;
    use crate::fetch::ladder::Ladder;
    use crate::guard::AddressPolicy;

    fn address(raw: &str) -> Url {
        Url::parse(raw).expect("test address parses")
    }

    fn path_of(raw: &str, kind: Kind) -> String {
        slashed(&local_path(&address(raw), kind))
    }

    #[test]
    fn pages_become_html_files_under_their_host() {
        assert_eq!(
            path_of("https://example.org/", Kind::Page),
            "example.org/index.html"
        );
        assert_eq!(
            path_of("https://example.org/docs", Kind::Page),
            "example.org/docs/index.html"
        );
        assert_eq!(
            path_of("https://example.org/docs/", Kind::Page),
            "example.org/docs/index.html"
        );
        assert_eq!(
            path_of("https://example.org/a/b.html", Kind::Page),
            "example.org/a/b.html"
        );
        assert_eq!(
            path_of("https://example.org/a/b.php", Kind::Page),
            "example.org/a/b.php.html"
        );
        assert_eq!(
            path_of("http://127.0.0.1:8080/x", Kind::Page),
            "127.0.0.1_8080/x/index.html"
        );
    }

    #[test]
    fn files_keep_their_name_and_a_query_makes_another_file() {
        assert_eq!(
            path_of("https://cdn.example.net/app.js", Kind::File),
            "cdn.example.net/app.js"
        );
        let versioned = path_of("https://cdn.example.net/app.js?v=3", Kind::File);
        assert!(versioned.starts_with("cdn.example.net/app_"), "{versioned}");
        assert!(versioned.ends_with(".js"), "{versioned}");
        assert_ne!(
            versioned,
            path_of("https://cdn.example.net/app.js?v=4", Kind::File)
        );
        assert_eq!(
            path_of("https://example.org/fonts/", Kind::File),
            "example.org/fonts/index"
        );
    }

    #[test]
    fn no_address_can_leave_the_output_folder() {
        for hostile in [
            "https://example.org/%2e%2e/%2e%2e/etc/passwd",
            "https://example.org/..%2f..%2fsecret",
            "https://example.org/a/%5C..%5Cb",
            "https://example.org/~/.ssh/authorized_keys",
        ] {
            let path = local_path(&address(hostile), Kind::File);
            assert!(
                path.starts_with("example.org"),
                "{hostile}: {}",
                path.display()
            );
            assert!(
                path.components()
                    .all(|part| matches!(part, Component::Normal(_))),
                "{hostile}: {}",
                path.display()
            );
        }
        assert_eq!(safe_segment(".."), "_");
        assert_eq!(safe_segment("a b/c"), "a_b_c");
        assert_eq!(safe_segment(&"x".repeat(300)).len(), MAX_SEGMENT_LENGTH);
    }

    #[test]
    fn links_between_files_are_relative() {
        let link = |from: &str, to: &str| relative_link(Path::new(from), Path::new(to));
        assert_eq!(
            link("example.org/index.html", "example.org/app.css"),
            "app.css"
        );
        assert_eq!(
            link("example.org/docs/index.html", "example.org/app.css"),
            "../app.css"
        );
        assert_eq!(
            link("example.org/index.html", "example.org/docs/index.html"),
            "docs/index.html"
        );
        assert_eq!(
            link("example.org/a/b/c.html", "cdn.example.net/x/y.png"),
            "../../../cdn.example.net/x/y.png"
        );
        assert_eq!(
            link("example.org/index.html", "example.org/index.html"),
            "index.html"
        );
    }

    #[test]
    fn a_stylesheet_has_its_addresses_rewritten() {
        let css = r#"@import "base.css"; @import url(theme.css);
body { background: url( 'img/bg.png' ) } .i { mask: url(data:image/svg+xml;base64,AAAA) }
@font-face { src: url("/fonts/a.woff2?v=2") format("woff2"), url(#local) }"#;
        let base = address("https://example.org/css/site.css");
        let mut seen = Vec::new();
        let rewritten = rewrite_css(css, &base, &mut |found, kind| {
            seen.push((found.to_string(), kind));
            found
                .path()
                .ends_with(".png")
                .then(|| "../local/bg.png".to_owned())
        });
        assert_eq!(
            seen,
            [
                (
                    "https://example.org/css/base.css".to_owned(),
                    Kind::Stylesheet
                ),
                (
                    "https://example.org/css/theme.css".to_owned(),
                    Kind::Stylesheet
                ),
                ("https://example.org/css/img/bg.png".to_owned(), Kind::File),
                (
                    "https://example.org/fonts/a.woff2?v=2".to_owned(),
                    Kind::File
                ),
            ]
        );
        assert!(
            rewritten.contains(r#"url("../local/bg.png")"#),
            "{rewritten}"
        );
        // What was not copied is written in full, so it still loads from the site.
        assert!(
            rewritten.contains(r#"@import "https://example.org/css/base.css""#),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(r#"url("https://example.org/fonts/a.woff2?v=2")"#),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("url(data:image/svg+xml;base64,AAAA)"),
            "{rewritten}"
        );
        assert!(rewritten.contains("url(#local)"), "{rewritten}");
    }

    #[test]
    fn relative_addresses_follow_the_base_of_the_page() {
        let html =
            r#"<html><head><base href="/assets/"></head><body><img src="a.png"></body></html>"#;
        let mut seen = Vec::new();
        let rewritten = walk(
            html,
            &address("https://example.org/guide/"),
            &mut |found, _| {
                seen.push(found.to_string());
                Some("local/a.png".to_owned())
            },
        );
        assert_eq!(seen, ["https://example.org/assets/a.png"]);
        assert!(!rewritten.contains("<base"), "{rewritten}");
        assert!(rewritten.contains(r#"src="local/a.png""#), "{rewritten}");
    }

    const PAGE: &str = r##"<html><head><title>T</title>
<link rel="stylesheet" href="/css/site.css" integrity="sha384-abc">
<link rel="shortcut icon" href="favicon.ico">
<style>h1 { background: url(img/h1.png) }</style>
<script src="https://cdn.example.net/app.js" integrity="sha384-def"></script></head>
<body style="background: url('img/body.png')">
<img src="img/a.png" srcset="img/a.png 1x, img/a@2x.png 2x">
<img src="data:image/png;base64,AAAA">
<a href="/docs#install">Docs</a> <a href="#top">Top</a> <a href="mailto:hello@example.org">Mail</a> <a href="https://other.example/">Other</a>
</body></html>"##;

    #[test]
    fn a_page_is_walked_through_every_kind_of_reference() {
        let page = address("https://example.org/guide/");
        let mut seen = Vec::new();
        walk(PAGE, &page, &mut |found, kind| {
            seen.push((found.to_string(), kind));
            None
        });
        let files: Vec<&str> = seen
            .iter()
            .filter(|(_, kind)| *kind != Kind::Page)
            .map(|(found, _)| found.as_str())
            .collect();
        for expected in [
            "https://example.org/css/site.css",
            "https://example.org/guide/favicon.ico",
            "https://cdn.example.net/app.js",
            "https://example.org/guide/img/a.png",
            "https://example.org/guide/img/a@2x.png",
            "https://example.org/guide/img/body.png",
            "https://example.org/guide/img/h1.png",
        ] {
            assert!(
                files.contains(&expected),
                "{expected} missing from {files:?}"
            );
        }
        assert!(seen.contains(&(
            "https://example.org/css/site.css".to_owned(),
            Kind::Stylesheet
        )));
        assert!(seen.contains(&("https://example.org/docs#install".to_owned(), Kind::Page)));
        assert!(!files.iter().any(|found| found.starts_with("data:")));
    }

    #[test]
    fn a_page_is_rewritten_to_its_local_files() {
        let page = address("https://example.org/guide/");
        let rewritten = walk(PAGE, &page, &mut |found, kind| match kind {
            Kind::Page => found
                .path()
                .starts_with("/docs")
                .then(|| "../docs/index.html#install".to_owned()),
            _ => Some(format!("local/{}", found.path().trim_start_matches('/'))),
        });
        assert!(!rewritten.contains("integrity"), "{rewritten}");
        assert!(
            rewritten.contains(r#"href="local/css/site.css""#),
            "{rewritten}"
        );
        assert!(rewritten.contains(r#"src="local/app.js""#), "{rewritten}");
        assert!(
            rewritten.contains(r#"srcset="local/guide/img/a.png 1x, local/guide/img/a@2x.png 2x""#),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(r#"url("local/guide/img/h1.png")"#),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("local/guide/img/body.png"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(r#"href="../docs/index.html#install""#),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("data:image/png;base64,AAAA"),
            "{rewritten}"
        );
        assert!(rewritten.contains(r##"href="#top""##), "{rewritten}");
        assert!(
            rewritten.contains(r#"href="mailto:hello@example.org""#),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(r#"href="https://other.example/""#),
            "{rewritten}"
        );
    }

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "deepcrawl-clone-test-{}-{name}",
            std::process::id()
        ));
        // Left over from an earlier run that was interrupted; absent otherwise.
        let _cleared = std::fs::remove_dir_all(&directory);
        directory
    }

    fn loopback_site() -> Site {
        let ladder =
            Ladder::request_only(AddressPolicy::PublicAndLoopback).expect("the ladder builds");
        Site::new(Arc::new(ladder), None)
    }

    #[tokio::test]
    async fn a_page_is_cloned_with_its_stylesheet_and_what_the_stylesheet_needs() {
        let origin = test_server::spawn().await;
        let output = scratch("one-page");
        let start = format!("{origin}/clone/");
        let site = loopback_site();
        let request = CloneRequest {
            url: &start,
            output: &output,
            depth: 0,
            max_pages: 20,
            start: Start::Request,
        };
        let report = clone_site(&site, request)
            .await
            .expect("the page is cloned");

        assert_eq!(report.pages, 1);
        assert_eq!(report.assets_downloaded, 4, "{:?}", report.files);
        assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
        assert!(
            report.failures[0].contains("/clone/missing.png"),
            "{:?}",
            report.failures
        );
        let host = origin.trim_start_matches("http://").replace(':', "_");
        assert_eq!(
            report.entry,
            output.join(&host).join("clone").join("index.html")
        );

        let page = std::fs::read_to_string(&report.entry).expect("the page is on disk");
        assert!(page.contains(r#"href="site.css""#), "{page}");
        assert!(page.contains(r#"src="logo.png""#), "{page}");
        // The image that could not be downloaded still points at the site.
        assert!(
            page.contains(&format!(r#"src="{origin}/clone/missing.png""#)),
            "{page}"
        );
        let css = std::fs::read_to_string(output.join(&host).join("clone").join("site.css"))
            .expect("the stylesheet is on disk");
        assert!(css.contains(r#"url("fonts/a.woff2")"#), "{css}");
        assert!(css.contains(r#"@import "more.css""#), "{css}");
        let logo = std::fs::read(output.join(&host).join("clone").join("logo.png"))
            .expect("the image is on disk");
        assert_eq!(logo, test_server::LOGO_BYTES);

        // A second clone into the same folder downloads the stylesheets only.
        let again = clone_site(&site, request)
            .await
            .expect("the page is cloned again");
        assert_eq!((again.assets_downloaded, again.assets_reused), (2, 2));
        std::fs::remove_dir_all(output).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_clone_does_not_copy_a_page_robots_disallows_behind_a_redirect() {
        let origin = test_server::spawn().await;
        let output = scratch("redirect");
        let start = format!("{origin}/hop/");
        let report = clone_site(
            &loopback_site(),
            CloneRequest {
                url: &start,
                output: &output,
                depth: 1,
                max_pages: 20,
                start: Start::Request,
            },
        )
        .await
        .expect("the site is cloned");

        // /hop/door is allowed and redirects to /site/private/secret, which is not.
        assert_eq!(
            report.pages, 3,
            "the first page, the draft and the plain page"
        );
        assert_eq!(report.left_by_robots, 1);
        std::fs::remove_dir_all(output).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_deeper_clone_links_its_pages_together() {
        let origin = test_server::spawn().await;
        let output = scratch("two-levels");
        let start = format!("{origin}/site/");
        let report = clone_site(
            &loopback_site(),
            CloneRequest {
                url: &start,
                output: &output,
                depth: 1,
                max_pages: 20,
                start: Start::Request,
            },
        )
        .await
        .expect("the site is cloned");

        assert_eq!(report.pages, 3, "the first page and the two it links to");
        assert_eq!(report.left_by_robots, 1);
        let home = std::fs::read_to_string(&report.entry).expect("the page is on disk");
        assert!(home.contains(r#"href="a/index.html""#), "{home}");
        assert!(home.contains(r#"href="b/index.html""#), "{home}");
        // Not cloned: the link goes to the site.
        assert!(
            home.contains(&format!(r#"href="{origin}/site/private/secret""#)),
            "{home}"
        );
        std::fs::remove_dir_all(output).expect("the scratch directory is removed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nothing_is_written_through_a_symbolic_link() {
        let origin = test_server::spawn().await;
        let host = origin.trim_start_matches("http://").replace(':', "_");
        let start = format!("{origin}/clone/");
        let site = loopback_site();

        // The folder of the host is a link to somewhere else: the clone is refused.
        let output = scratch("link-output");
        let outside = scratch("link-outside");
        std::fs::create_dir_all(&output).expect("the scratch directory is created");
        std::fs::create_dir_all(&outside).expect("the scratch directory is created");
        // As an earlier clone left it: without the marker the folder is refused whole.
        std::fs::write(output.join(MARKER), MARKER_TEXT).expect("the marker is written");
        std::os::unix::fs::symlink(&outside, output.join(&host)).expect("the link is created");
        let request = CloneRequest {
            url: &start,
            output: &output,
            depth: 0,
            max_pages: 20,
            start: Start::Request,
        };
        let error = clone_site(&site, request)
            .await
            .expect_err("the page cannot be written");
        assert!(error.to_string().contains("symbolic link"), "{error}");
        let escaped = std::fs::read_dir(&outside)
            .expect("the outside directory is listed")
            .count();
        assert_eq!(escaped, 0, "nothing reached the target of the link");

        // One file is a link: that file alone is left out, and the page says where it is.
        std::fs::remove_file(output.join(&host)).expect("the link is removed");
        let folder = output.join(&host).join("clone");
        std::fs::create_dir_all(&folder).expect("the folder is created");
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, "untouched").expect("the victim is written");
        std::os::unix::fs::symlink(&victim, folder.join("site.css")).expect("the link is created");
        let report = clone_site(&site, request)
            .await
            .expect("the page is cloned");
        assert_eq!(
            std::fs::read_to_string(&victim).expect("the victim is read"),
            "untouched"
        );
        assert!(
            report
                .failures
                .iter()
                .any(|failure| failure.contains("site.css") && failure.contains("symbolic link")),
            "{:?}",
            report.failures
        );
        let page = std::fs::read_to_string(&report.entry).expect("the page is on disk");
        assert!(
            page.contains(&format!(r#"href="{origin}/clone/site.css""#)),
            "{page}"
        );
        std::fs::remove_dir_all(output).expect("the scratch directory is removed");
        std::fs::remove_dir_all(outside).expect("the scratch directory is removed");
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .expect("the folder is listed")
            .map(|entry| {
                entry
                    .expect("the entry is read")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort_unstable();
        names
    }

    #[tokio::test]
    async fn a_new_or_empty_folder_is_marked_and_an_earlier_clone_is_taken_again() {
        let root = scratch("folders");
        let absent = root.join("not").join("there").join("yet");
        let folder = prepare_folder(&absent)
            .await
            .expect("a folder that does not exist is created");
        assert_eq!(
            folder,
            std::fs::canonicalize(&absent).expect("the folder exists")
        );
        assert_eq!(names_in(&absent), [MARKER]);

        let empty = root.join("empty");
        std::fs::create_dir(&empty).expect("the folder is created");
        prepare_folder(&empty)
            .await
            .expect("an empty folder is taken");
        assert_eq!(names_in(&empty), [MARKER]);

        // What an earlier clone left, and whatever was added since, does not get in the way.
        std::fs::write(empty.join("index.html"), "<p>earlier</p>").expect("the file is written");
        prepare_folder(&empty)
            .await
            .expect("the folder of an earlier clone is taken again");
        assert_eq!(names_in(&empty), [MARKER, "index.html"]);
        std::fs::remove_dir_all(root).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_folder_that_no_clone_made_is_refused() {
        let root = scratch("refused-folders");
        let documents = root.join("documents");
        std::fs::create_dir_all(&documents).expect("the folder is created");
        std::fs::write(documents.join("thesis.txt"), "years of work").expect("the file is written");

        let refusal = prepare_folder(&documents)
            .await
            .expect_err("a folder with files of the user is refused");
        assert!(refusal.contains("already holds files"), "{refusal}");
        assert!(refusal.contains(MARKER), "{refusal}");
        assert_eq!(names_in(&documents), ["thesis.txt"], "nothing was added");

        let a_file = documents.join("thesis.txt");
        let refusal = prepare_folder(&a_file)
            .await
            .expect_err("a file is not a folder");
        assert_eq!(refusal, "it is a file, not a folder");

        // A marker that is a folder is not the file a clone leaves.
        let odd = root.join("odd");
        std::fs::create_dir_all(odd.join(MARKER)).expect("the folder is created");
        assert!(prepare_folder(&odd).await.is_err());

        for unclear in ["copies/site", "../site"] {
            assert!(
                prepare_folder(Path::new(unclear)).await.is_err(),
                "{unclear}"
            );
        }
        assert!(
            prepare_folder(&root.join("a").join("..").join("b"))
                .await
                .is_err()
        );
        assert_eq!(names_in(&root), ["documents", "odd"], "nothing was created");
        std::fs::remove_dir_all(root).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_refused_folder_stops_the_clone_before_anything_is_written() {
        let origin = test_server::spawn().await;
        let output = scratch("not-a-clone");
        std::fs::create_dir_all(&output).expect("the scratch directory is created");
        std::fs::write(output.join("notes.txt"), "mine").expect("the file is written");
        let start = format!("{origin}/clone/");
        let error = clone_site(
            &loopback_site(),
            CloneRequest {
                url: &start,
                output: &output,
                depth: 0,
                max_pages: 20,
                start: Start::Request,
            },
        )
        .await
        .expect_err("the folder is refused");
        assert!(matches!(error, CloneError::Folder { .. }), "{error}");
        assert!(
            error.to_string().contains("cannot receive a clone"),
            "{error}"
        );
        assert_eq!(names_in(&output), ["notes.txt"]);
        std::fs::remove_dir_all(output).expect("the scratch directory is removed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_folder_is_never_a_symbolic_link() {
        let root = scratch("linked-folder");
        let real = root.join("real");
        std::fs::create_dir_all(&real).expect("the folder is created");
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("the link is created");

        let refusal = prepare_folder(&link)
            .await
            .expect_err("a link is not written to");
        assert!(refusal.contains("symbolic link"), "{refusal}");
        assert!(names_in(&real).is_empty(), "nothing reached the target");

        // A link that leads nowhere is not a folder to create either.
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink(root.join("nowhere"), &dangling).expect("the link is created");
        assert!(prepare_folder(&dangling).await.is_err());
        assert!(prepare_folder(&dangling.join("copy")).await.is_err());
        assert!(!root.join("nowhere").exists());

        // A link among the parents is the user's layout: the files go where it leads,
        // and that place is the one returned.
        let folder = prepare_folder(&link.join("sites").join("copy"))
            .await
            .expect("the folder is created behind the link");
        let behind = std::fs::canonicalize(&real)
            .expect("the folder exists")
            .join("sites")
            .join("copy");
        assert_eq!(folder, behind);
        assert_eq!(names_in(&behind), [MARKER]);
        std::fs::remove_dir_all(root).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_clone_goes_on_from_where_its_first_page_was_redirected() {
        let asked = crate::site::tests::spawn_moved_site().await;
        let moved = asked.replace("127.0.0.1", "localhost");
        let output = scratch("moved-site");
        let report = clone_site(
            &loopback_site(),
            CloneRequest {
                url: &asked,
                output: &output,
                depth: 1,
                max_pages: 20,
                start: Start::Request,
            },
        )
        .await
        .expect("the site is cloned");

        let host = moved.trim_start_matches("http://").replace(':', "_");
        assert_eq!(
            report.entry,
            output.join(&host).join("home").join("index.html")
        );
        assert_eq!(report.pages, 2, "the page it landed on and /next");
        // The host first asked is no longer the site: a redirect back to it is refused.
        assert_eq!(
            report.failures,
            [format!(
                "{moved}/out: redirects to another site ({asked}/old)"
            )]
        );
        let home = std::fs::read_to_string(&report.entry).expect("the page is on disk");
        assert!(home.contains(r#"href="../next/index.html""#), "{home}");
        assert!(home.contains(&format!(r#"href="{asked}/old""#)), "{home}");
        std::fs::remove_dir_all(output).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_local_address_is_not_cloned() {
        let site = Site::new(Arc::new(Ladder::new().expect("the ladder builds")), None);
        let output = scratch("refused");
        let error = clone_site(
            &site,
            CloneRequest {
                url: "http://127.0.0.1:5173/",
                output: &output,
                depth: 0,
                max_pages: 1,
                start: Start::Request,
            },
        )
        .await
        .expect_err("the address is refused");
        assert!(
            matches!(error, CloneError::Read(ReadError::Guard(_))),
            "{error}"
        );
        assert!(!output.exists(), "nothing is written for a refused address");
    }
}
