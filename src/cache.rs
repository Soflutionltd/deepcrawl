//! Pages already read, kept on disk so that a crawl does not fetch them twice.
//!
//! A crawl that ran out of time is called again; what it had read comes back from here.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::extract::Extracted;
use crate::fetch::Engine;
use crate::fetch::ladder::{Reading, Start};

/// Environment variable naming the cache directory, when the system one is not wanted.
pub const CACHE_DIRECTORY_VARIABLE: &str = "DEEPCRAWL_CACHE_DIR";
/// Changes whenever the stored shape does: older entries are then simply not found.
const FORMAT: u32 = 1;
/// Entries older than this are deleted, whatever age a caller would accept.
pub const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// Numbers the drafts of this process, so that two writes of one entry never share a file.
static DRAFTS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("the cache at {directory} could not be written: {reason}")]
    Write { directory: String, reason: String },
    #[error("the cache at {directory} could not be cleaned: {reason}")]
    Sweep { directory: String, reason: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    format: u32,
    /// Seconds since the Unix epoch.
    stored_at: u64,
    page_url: String,
    engine: Engine,
    extracted: Extracted,
}

#[derive(Debug, Clone)]
pub struct Cache {
    directory: PathBuf,
}

impl Cache {
    /// The cache directory of this system, or `None` when it has none.
    pub fn locate() -> Option<Self> {
        if let Some(chosen) = std::env::var_os(CACHE_DIRECTORY_VARIABLE).filter(|v| !v.is_empty()) {
            return Some(Self::at(PathBuf::from(chosen)));
        }
        let variable = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let system_caches = if cfg!(target_os = "macos") {
            variable("HOME").map(|home| home.join("Library").join("Caches"))
        } else if cfg!(target_os = "windows") {
            variable("LOCALAPPDATA")
        } else {
            variable("XDG_CACHE_HOME").or_else(|| variable("HOME").map(|home| home.join(".cache")))
        };
        system_caches.map(|caches| Self::at(caches.join("deepcrawl")))
    }

    pub fn at(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Where the references of tracked pages are kept: a folder of this directory, which
    /// the sweep of the cache leaves alone.
    pub fn tracked_directory(&self) -> PathBuf {
        self.directory.join("tracked")
    }

    /// The reading stored for this address, when there is one no older than `max_age`.
    ///
    /// A missing, unreadable or outdated entry is a miss: the page is then read again.
    pub async fn load(&self, url: &Url, start: Start, max_age: Duration) -> Option<Reading> {
        let stored = tokio::fs::read(self.entry_path(url, start)).await.ok()?;
        let entry: Entry = serde_json::from_slice(&stored).ok()?;
        if entry.format != FORMAT || now().saturating_sub(entry.stored_at) > max_age.as_secs() {
            return None;
        }
        Some(Reading {
            page_url: Url::parse(&entry.page_url).ok()?,
            engine: entry.engine,
            extracted: entry.extracted,
            // Only readings without a caveat are stored.
            caveat: None,
            document: false,
        })
    }

    pub async fn store(
        &self,
        url: &Url,
        start: Start,
        reading: &Reading,
    ) -> Result<(), CacheError> {
        let entry = Entry {
            format: FORMAT,
            stored_at: now(),
            page_url: reading.page_url.to_string(),
            engine: reading.engine,
            extracted: reading.extracted.clone(),
        };
        let failed = |reason: String| CacheError::Write {
            directory: self.directory.display().to_string(),
            reason,
        };
        let serialized = serde_json::to_vec(&entry).map_err(|error| failed(error.to_string()))?;
        tokio::fs::create_dir_all(&self.directory)
            .await
            .map_err(|error| failed(error.to_string()))?;
        // Written beside the entry and renamed over it, so a reader never sees half a file.
        let destination = self.entry_path(url, start);
        let draft = destination.with_extension(format!(
            "{}-{}.tmp",
            std::process::id(),
            DRAFTS.fetch_add(1, Ordering::Relaxed)
        ));
        let written = match tokio::fs::write(&draft, serialized).await {
            Ok(()) => tokio::fs::rename(&draft, &destination).await,
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            let _removed = tokio::fs::remove_file(&draft).await;
            return Err(failed(error.to_string()));
        }
        Ok(())
    }

    /// Deletes the entries older than [`RETENTION`].
    pub async fn sweep(&self) -> Result<(), CacheError> {
        let failed = |reason: String| CacheError::Sweep {
            directory: self.directory.display().to_string(),
            reason,
        };
        let mut entries = match tokio::fs::read_dir(&self.directory).await {
            Ok(entries) => entries,
            // Nothing was ever stored.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed(error.to_string())),
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| failed(error.to_string()))?
        {
            let metadata = entry
                .metadata()
                .await
                .map_err(|error| failed(error.to_string()))?;
            let modified = metadata
                .modified()
                .map_err(|error| failed(error.to_string()))?;
            // A file dated in the future has no age yet: it is kept.
            let expired = modified.elapsed().is_ok_and(|age| age > RETENTION);
            // The directory may be one the user chose and keeps other things in.
            if metadata.is_file() && expired && is_an_entry(&entry.file_name().to_string_lossy()) {
                tokio::fs::remove_file(entry.path())
                    .await
                    .map_err(|error| failed(error.to_string()))?;
            }
        }
        Ok(())
    }

    fn entry_path(&self, url: &Url, start: Start) -> PathBuf {
        let rung = match start {
            Start::Request => "request",
            Start::Browser => "browser",
            Start::RequestOnly => "request-only",
        };
        let digest = Sha256::digest(format!("{rung}\n{url}").as_bytes());
        self.directory.join(format!("{}.json", hex::encode(digest)))
    }
}

/// True for the names this cache gives its files: a SHA-256 in hexadecimal, then `.json`,
/// or `.<process>-<number>.tmp` for a draft left behind by a write that was interrupted.
fn is_an_entry(file_name: &str) -> bool {
    let Some((digest, extension)) = file_name.split_once('.') else {
        return false;
    };
    let is_a_digest = digest.len() == 64
        && digest
            .chars()
            .all(|character| matches!(character, '0'..='9' | 'a'..='f'));
    is_a_digest && (extension == "json" || extension.ends_with(".tmp"))
}

fn now() -> u64 {
    // A clock set before 1970 makes every entry look stale, which only costs a fetch.
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since_epoch| since_epoch.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> Cache {
        let directory = std::env::temp_dir().join(format!(
            "deepcrawl-cache-test-{}-{name}",
            std::process::id()
        ));
        // Left over from an earlier run that was interrupted; absent otherwise.
        let _cleared = std::fs::remove_dir_all(&directory);
        Cache::at(directory)
    }

    fn address() -> Url {
        Url::parse("https://example.org/guide?page=2").expect("test address parses")
    }

    fn reading() -> Reading {
        Reading {
            page_url: Url::parse("https://example.org/guide/").expect("test address parses"),
            engine: Engine::Moli,
            extracted: Extracted {
                title: "Guide".to_owned(),
                description: "A guide.".to_owned(),
                markdown: "Body text.".to_owned(),
                links: vec!["https://example.org/next".to_owned()],
                images: vec!["https://example.org/a.png".to_owned()],
            },
            caveat: None,
            document: false,
        }
    }

    #[tokio::test]
    async fn a_stored_reading_comes_back_as_it_was() {
        let cache = scratch("round-trip");
        cache
            .store(&address(), Start::Request, &reading())
            .await
            .expect("the entry is written");
        let loaded = cache
            .load(&address(), Start::Request, Duration::from_secs(60))
            .await
            .expect("the entry is found");
        assert_eq!(loaded.page_url, reading().page_url);
        assert_eq!(loaded.engine, Engine::Moli);
        assert_eq!(loaded.extracted, reading().extracted);
        std::fs::remove_dir_all(&cache.directory).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn another_address_or_another_start_is_a_miss() {
        let cache = scratch("misses");
        cache
            .store(&address(), Start::Request, &reading())
            .await
            .expect("the entry is written");
        let fresh = Duration::from_secs(60);
        let other = Url::parse("https://example.org/guide?page=3").expect("test address parses");
        assert!(cache.load(&other, Start::Request, fresh).await.is_none());
        assert!(
            cache
                .load(&address(), Start::Browser, fresh)
                .await
                .is_none()
        );
        std::fs::remove_dir_all(&cache.directory).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn an_entry_older_than_asked_is_a_miss() {
        let cache = scratch("stale");
        let mut old = Entry {
            format: FORMAT,
            stored_at: now() - 600,
            page_url: reading().page_url.to_string(),
            engine: Engine::Http,
            extracted: reading().extracted,
        };
        std::fs::create_dir_all(&cache.directory).expect("the scratch directory is created");
        let path = cache.entry_path(&address(), Start::Request);
        std::fs::write(
            &path,
            serde_json::to_vec(&old).expect("the entry serialises"),
        )
        .expect("the entry is written");
        let page = address();
        let load = |max_age| cache.load(&page, Start::Request, Duration::from_secs(max_age));
        assert!(load(300).await.is_none());
        assert!(load(900).await.is_some());

        old.format = FORMAT + 1;
        std::fs::write(
            &path,
            serde_json::to_vec(&old).expect("the entry serialises"),
        )
        .expect("the entry is written");
        assert!(load(900).await.is_none());

        std::fs::write(&path, b"not json").expect("the entry is written");
        assert!(load(900).await.is_none());
        std::fs::remove_dir_all(&cache.directory).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn the_same_page_stored_many_times_at_once_leaves_one_entry() {
        let cache = scratch("together");
        let page = address();
        let read = reading();
        let stored =
            futures::future::join_all((0..32).map(|_| cache.store(&page, Start::Request, &read)))
                .await;
        assert!(stored.iter().all(Result::is_ok), "{stored:?}");
        let files = std::fs::read_dir(&cache.directory)
            .expect("the directory exists")
            .count();
        assert_eq!(files, 1, "no draft is left behind");
        assert!(
            cache
                .load(&page, Start::Request, Duration::from_secs(60))
                .await
                .is_some()
        );
        std::fs::remove_dir_all(&cache.directory).expect("the scratch directory is removed");
    }

    #[test]
    fn only_files_named_like_entries_are_swept() {
        let digest = "a".repeat(64);
        assert!(is_an_entry(&format!("{digest}.json")));
        assert!(is_an_entry(&format!("{digest}.4242.tmp")));
        assert!(is_an_entry(&format!("{digest}.4242-7.tmp")));
        assert!(!is_an_entry(&format!("{digest}.txt")));
        assert!(!is_an_entry(&format!("{}.json", "a".repeat(63))));
        assert!(!is_an_entry(&format!("{}.json", "G".repeat(64))));
        assert!(!is_an_entry("notes.json"));
        assert!(!is_an_entry("README"));
    }

    #[tokio::test]
    async fn sweeping_keeps_recent_entries_and_accepts_a_cache_never_used() {
        let cache = scratch("sweep");
        cache.sweep().await.expect("an absent cache is clean");
        cache
            .store(&address(), Start::Request, &reading())
            .await
            .expect("the entry is written");
        cache.sweep().await.expect("the cache is swept");
        assert!(
            cache
                .load(&address(), Start::Request, Duration::from_secs(60))
                .await
                .is_some()
        );
        std::fs::remove_dir_all(&cache.directory).expect("the scratch directory is removed");
    }
}
