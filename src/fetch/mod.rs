//! The ways deepcrawl can obtain a page, from the cheapest to the heaviest.

pub mod chrome;
pub mod http;
pub mod ladder;
pub mod moli;

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::guard::GuardError;

/// What read a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// One HTTP request, no JavaScript.
    Http,
    /// The Moli headless engine: runs JavaScript, no Chrome needed.
    Moli,
    /// The Chrome installed on this machine, headless.
    Chrome,
}

impl fmt::Display for Engine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Http => "http",
            Self::Moli => "moli",
            Self::Chrome => "chrome",
        })
    }
}

/// A page as it came back from an engine, before any extraction.
#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub html: String,
    /// Address of the page once redirects were followed.
    pub final_url: Url,
    pub engine: Engine,
}

/// Why one engine did not return a page.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The address is off limits: no other engine may be tried.
    #[error(transparent)]
    Guard(#[from] GuardError),
    #[error("not available ({0})")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
    #[error("HTTP {0}")]
    Status(u16),
    #[error("empty page")]
    Empty,
    #[error("no answer within {0} s")]
    Timeout(u64),
}

/// First executable called `name` on the PATH.
fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}
