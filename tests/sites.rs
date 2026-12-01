//! The bench: 23 public addresses read through the real server, from plain pages to pages
//! behind anti-bot layers, and one PDF document. It measures what a release reads and how fast.
//!
//! It is not part of `cargo test`: it needs the network, and protected sites start
//! refusing an address that reads them several times in a day. Run it on purpose:
//!
//! ```text
//! cargo test --release --locked --test sites -- --ignored --nocapture
//! ```
//!
//! A second run within twenty hours is skipped unless `DEEPCRAWL_SITES_AGAIN=1` is set.
//! `DEEPCRAWL_SITES_ONLY=<part of an address>` reads the matching sites only.
//! Every page read is kept under `target/tmp/sites/`, beside `results.tsv`.

mod support;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde_json::json;
use support::Client;

const SITES: &str = include_str!("sites.json");
/// Protected sites remember an address for about a day.
const REST_BETWEEN_RUNS: Duration = Duration::from_secs(20 * 60 * 60);

#[derive(Debug, Deserialize)]
struct Site {
    kind: String,
    url: String,
    /// Words of the page itself: finding them shows the content was read, not a shell.
    expect: String,
    /// A required site failing fails the bench; the others depend on the address asking.
    required: bool,
    #[serde(default)]
    note: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Read,
    /// Answered, with the server's own warning that it may not be the page.
    Doubtful,
    /// Answered without the expected words.
    Incomplete,
    Error,
}

struct Row {
    site: Site,
    verdict: Verdict,
    engine: String,
    seconds: f64,
    characters: usize,
    detail: String,
}

/// Judges an answer of `deepcrawl_scrape` for a site.
fn judge(text: &str, is_error: bool, expect: &str) -> Verdict {
    // The expected words are looked for in the page, not in the list of links after it.
    let body = text.split("\n---\n## ").next().unwrap_or_default();
    if is_error {
        Verdict::Error
    } else if body.contains("\n**Warning:** ") {
        Verdict::Doubtful
    } else if body.to_lowercase().contains(&expect.to_lowercase()) {
        Verdict::Read
    } else {
        Verdict::Incomplete
    }
}

fn file_name(url: &str) -> String {
    let safe: String = url
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    format!("{safe}.md")
}

/// True when the bench ran too recently to run again without being asked to.
fn ran_recently(stamp: &Path) -> bool {
    let Ok(last_run) = std::fs::metadata(stamp).and_then(|found| found.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(last_run)
        .is_ok_and(|since| since < REST_BETWEEN_RUNS)
}

#[test]
fn the_list_of_sites_is_well_formed() {
    let sites: Vec<Site> = serde_json::from_str(SITES).expect("tests/sites.json parses");
    assert_eq!(sites.len(), 23);
    for site in &sites {
        assert!(site.url.starts_with("https://"), "{}", site.url);
        assert!(!site.expect.trim().is_empty(), "{}", site.url);
        assert!(
            ["static", "document", "javascript", "protected"].contains(&site.kind.as_str()),
            "{}",
            site.url
        );
        // A site that may fail says why, so that a failure is not a surprise.
        assert!(site.required || !site.note.is_empty(), "{}", site.url);
    }
}

#[test]
fn answers_are_judged_on_the_page_and_its_warning() {
    let page = "# T\n\n**URL:** https://a.example/\n**Engine:** http\n\nThe runtime starts.\n\n---\n## Links (1)\n- https://a.example/compiler";
    assert_eq!(judge(page, false, "Runtime"), Verdict::Read);
    assert_eq!(
        judge(page, false, "compiler"),
        Verdict::Incomplete,
        "found in the links only"
    );
    assert_eq!(judge("Erreur: HTTP 403", true, "runtime"), Verdict::Error);
    let doubtful = "**URL:** https://a.example/\n**Engine:** http\n**Warning:** only 30 characters were read.\n\nThe runtime";
    assert_eq!(judge(doubtful, false, "runtime"), Verdict::Doubtful);
}

#[test]
#[ignore = "reads 23 public sites: run on purpose, at most once a day"]
fn the_sites_of_the_bench_are_read() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sites");
    std::fs::create_dir_all(&folder).expect("the results folder is created");
    let stamp = folder.join("last-run");
    let only = std::env::var("DEEPCRAWL_SITES_ONLY").ok();
    let again = std::env::var_os("DEEPCRAWL_SITES_AGAIN").is_some();
    if only.is_none() && !again && ran_recently(&stamp) {
        println!(
            "SKIPPED: the bench ran less than {} hours ago. Protected sites refuse an address that insists. Set DEEPCRAWL_SITES_AGAIN=1 to run it anyway.",
            REST_BETWEEN_RUNS.as_secs() / 3600
        );
        return;
    }

    let sites: Vec<Site> = serde_json::from_str(SITES).expect("tests/sites.json parses");
    let mut client = Client::start();
    let mut rows = Vec::new();
    for site in sites {
        if only
            .as_ref()
            .is_some_and(|part| !site.url.contains(part.as_str()))
        {
            continue;
        }
        let started = Instant::now();
        let answer = client.call("deepcrawl_scrape", json!({ "url": site.url }));
        let seconds = started.elapsed().as_secs_f64();
        std::fs::write(folder.join(file_name(&site.url)), &answer.text)
            .expect("the page read is kept");
        let body = answer.text.split("\n---\n## ").next().unwrap_or_default();
        let engine = body
            .lines()
            .find_map(|line| line.strip_prefix("**Engine:** "))
            .unwrap_or("-")
            .to_owned();
        let verdict = judge(&answer.text, answer.is_error, &site.expect);
        let detail = if verdict == Verdict::Error {
            answer.text.chars().take(300).collect()
        } else {
            String::new()
        };
        println!(
            "{:<10} {:<10} {:<7} {:>6.2}s {:>6}c  {}  {}",
            site.kind,
            format!("{verdict:?}"),
            engine,
            seconds,
            body.chars().count(),
            site.url,
            detail
        );
        rows.push(Row {
            characters: body.chars().count(),
            site,
            verdict,
            engine,
            seconds,
            detail,
        });
    }

    let table: String = rows
        .iter()
        .map(|row| {
            format!(
                "{}\t{:?}\t{}\t{:.2}\t{}\t{}\t{}\n",
                row.site.kind,
                row.verdict,
                row.engine,
                row.seconds,
                row.characters,
                row.site.url,
                row.detail
            )
        })
        .collect();
    std::fs::write(
        folder.join("results.tsv"),
        format!("kind\tverdict\tengine\tseconds\tcharacters\turl\tdetail\n{table}"),
    )
    .expect("the results are written");
    if only.is_none() {
        std::fs::write(&stamp, "").expect("the run is recorded");
    }

    let read = rows
        .iter()
        .filter(|row| row.verdict == Verdict::Read)
        .count();
    println!(
        "read {read} of {}; results in {}",
        rows.len(),
        folder.display()
    );
    for row in rows
        .iter()
        .filter(|row| row.verdict != Verdict::Read && !row.site.required)
    {
        println!(
            "not read, as may happen: {} ({})",
            row.site.url, row.site.note
        );
    }
    let broken: Vec<String> = rows
        .iter()
        .filter(|row| row.site.required && row.verdict != Verdict::Read)
        .map(|row| format!("{} ({:?}) {}", row.site.url, row.verdict, row.detail))
        .collect();
    assert!(
        broken.is_empty(),
        "sites that any address reads were not read:\n{}",
        broken.join("\n")
    );
}
