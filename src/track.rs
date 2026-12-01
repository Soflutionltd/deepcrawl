//! What changed on a page since it was last read with tracking on.
//!
//! The text of each tracked page is kept on disk, beside the cache, and replaced by
//! every tracked reading. The comparison is by lines: the lines that were there and
//! are gone, the lines that are new. It says what changed, not where.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

/// Numbers the drafts of this process, so that two readings of one page kept at the same
/// time never write into the same file.
static DRAFTS: AtomicU64 = AtomicU64::new(0);

/// Changes whenever the stored shape does: older references are then simply not found.
const FORMAT: u32 = 1;

#[derive(Debug, thiserror::Error)]
#[error("the reference of this page could not be kept in {directory}: {reason}")]
pub struct TrackError {
    directory: String,
    reason: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Reference {
    format: u32,
    /// Seconds since the Unix epoch.
    seen_at: u64,
    markdown: String,
}

/// A page compared with the last tracked reading of it.
#[derive(Debug, PartialEq, Eq)]
pub enum Comparison {
    /// Nothing to compare with: this reading is the first one kept.
    First,
    Same {
        since: u64,
    },
    Changed {
        since: u64,
        /// Lines of the page now that the reference did not have, in page order.
        added: Vec<String>,
        /// Lines of the reference the page no longer has, in their old order.
        removed: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct Tracker {
    directory: PathBuf,
}

impl Tracker {
    pub fn at(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Compares the text with the reference kept for this page, then keeps the text
    /// as the new reference. `view` names how the page was read: the article alone and
    /// the whole page are two texts, never compared with each other.
    pub async fn compare_and_keep(
        &self,
        page: &Url,
        view: &str,
        markdown: &str,
    ) -> Result<Comparison, TrackError> {
        let failed = |reason: String| TrackError {
            directory: self.directory.display().to_string(),
            reason,
        };
        let digest = Sha256::digest(format!("{view}\n{page}").as_bytes());
        let destination = self.directory.join(format!("{}.json", hex::encode(digest)));

        // A missing or unreadable reference is no reference: this reading becomes the first.
        let previous = match tokio::fs::read(&destination).await {
            Ok(stored) => serde_json::from_slice::<Reference>(&stored)
                .ok()
                .filter(|reference| reference.format == FORMAT),
            Err(_) => None,
        };
        let comparison = match &previous {
            None => Comparison::First,
            Some(reference) => {
                let (added, removed) = changed_lines(&reference.markdown, markdown);
                if added.is_empty() && removed.is_empty() {
                    Comparison::Same {
                        since: reference.seen_at,
                    }
                } else {
                    Comparison::Changed {
                        since: reference.seen_at,
                        added,
                        removed,
                    }
                }
            }
        };

        let reference = Reference {
            format: FORMAT,
            seen_at: now(),
            markdown: markdown.to_owned(),
        };
        let serialized =
            serde_json::to_vec(&reference).map_err(|error| failed(error.to_string()))?;
        tokio::fs::create_dir_all(&self.directory)
            .await
            .map_err(|error| failed(error.to_string()))?;
        // Written beside the reference and renamed over it, so a reader never sees half a file.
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
            // Nothing sweeps this folder: a draft that did not become the reference is removed here.
            let _removed = tokio::fs::remove_file(&draft).await;
            return Err(failed(error.to_string()));
        }
        Ok(comparison)
    }
}

/// The lines only the new text has, and the lines only the old one has. A line that is
/// in both as many times is unchanged, wherever it moved; empty lines do not count.
fn changed_lines(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
    let lines = |text: &str| -> Vec<String> {
        text.lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
    };
    let only_in = |these: &[String], those: &[String]| -> Vec<String> {
        let mut available: HashMap<&str, usize> = HashMap::new();
        for line in those {
            *available.entry(line.as_str()).or_default() += 1;
        }
        these
            .iter()
            .filter(|line| match available.get_mut(line.as_str()) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    false
                }
                _ => true,
            })
            .cloned()
            .collect()
    };
    let (old, new) = (lines(old), lines(new));
    (only_in(&new, &old), only_in(&old, &new))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since_epoch| since_epoch.as_secs())
        .unwrap_or(0)
}

/// Seconds since the Unix epoch as `2026-12-01 14:03 UTC`.
pub fn moment(seconds: u64) -> String {
    let days = seconds / 86_400;
    let (hour, minute) = ((seconds % 86_400) / 3_600, (seconds % 3_600) / 60);
    // Days to a date of the Gregorian calendar, counting from March so that the leap
    // day ends the year (the algorithm known as "civil from days").
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "deepcrawl-track-test-{}-{name}",
            std::process::id()
        ));
        // Left over from an earlier run that was interrupted; absent otherwise.
        let _cleared = std::fs::remove_dir_all(&directory);
        directory
    }

    fn page() -> Url {
        Url::parse("https://example.org/pricing").expect("test address parses")
    }

    #[tokio::test]
    async fn a_page_is_compared_with_its_last_tracked_reading() {
        let directory = scratch("compare");
        let tracker = Tracker::at(directory.clone());
        let before = "# Pricing\n\nStarter: 19 €\nPro: 49 €\n\nContact us.";
        let after = "# Pricing\n\nContact us.\nStarter: 19 €\nPro: 59 €\nEnterprise: on request";

        let first = tracker.compare_and_keep(&page(), "article", before).await;
        assert_eq!(first.expect("the reference is kept"), Comparison::First);
        let same = tracker.compare_and_keep(&page(), "article", before).await;
        assert!(matches!(same, Ok(Comparison::Same { .. })), "{same:?}");

        match tracker.compare_and_keep(&page(), "article", after).await {
            // A line that only moved is not a change.
            Ok(Comparison::Changed { added, removed, .. }) => {
                assert_eq!(added, ["Pro: 59 €", "Enterprise: on request"]);
                assert_eq!(removed, ["Pro: 49 €"]);
            }
            other => panic!("the page changed, got {other:?}"),
        }
        // The other view of the same page has its own reference.
        let whole = tracker.compare_and_keep(&page(), "page", after).await;
        assert_eq!(whole.expect("the reference is kept"), Comparison::First);
        std::fs::remove_dir_all(directory).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn a_reference_that_cannot_be_read_is_no_reference() {
        let directory = scratch("damaged");
        let tracker = Tracker::at(directory.clone());
        let kept = tracker.compare_and_keep(&page(), "article", "text").await;
        assert_eq!(kept.expect("the reference is kept"), Comparison::First);
        for file in std::fs::read_dir(&directory).expect("the directory exists") {
            std::fs::write(file.expect("an entry").path(), b"not json")
                .expect("the file is written");
        }
        let again = tracker.compare_and_keep(&page(), "article", "text").await;
        assert_eq!(again.expect("the reference is kept"), Comparison::First);
        std::fs::remove_dir_all(directory).expect("the scratch directory is removed");
    }

    #[tokio::test]
    async fn readings_kept_at_the_same_time_all_succeed_and_leave_one_reference() {
        let directory = scratch("together");
        let tracker = Tracker::at(directory.clone());
        let texts: Vec<String> = (0..16).map(|number| format!("version {number}")).collect();
        let tracked = page();
        let kept = futures::future::join_all(
            texts
                .iter()
                .map(|text| tracker.compare_and_keep(&tracked, "article", text)),
        )
        .await;
        assert!(kept.iter().all(Result::is_ok), "{kept:?}");
        let files: Vec<String> = std::fs::read_dir(&directory)
            .expect("the directory exists")
            .map(|file| {
                file.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(files.len(), 1, "{files:?}");
        // What is left is one whole reference, whichever reading came last.
        let after = tracker
            .compare_and_keep(&page(), "article", "version 3")
            .await;
        assert!(
            !matches!(after, Ok(Comparison::First) | Err(_)),
            "{after:?}"
        );
        std::fs::remove_dir_all(directory).expect("the scratch directory is removed");
    }

    #[test]
    fn repeated_lines_count_as_many_times_as_they_appear() {
        let (added, removed) = changed_lines("a\nb\nb\n\nc", "b\n  a  \nd\nb\nb");
        assert_eq!(added, ["d", "b"]);
        assert_eq!(removed, ["c"]);
    }

    #[test]
    fn a_moment_is_written_as_a_date_and_a_time() {
        assert_eq!(moment(0), "1970-01-01 00:00 UTC");
        assert_eq!(moment(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(moment(1_796_133_780), "2026-12-01 14:03 UTC");
        assert_eq!(moment(4_102_444_799), "2099-12-31 23:59 UTC");
    }
}
