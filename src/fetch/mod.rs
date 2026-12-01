//! The ways deepcrawl can obtain a page. Plain HTTP is the first and cheapest.

pub mod http;

use url::Url;

/// A page as it came back from the network, before any extraction.
#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub html: String,
    /// Address of the page once redirects were followed.
    pub final_url: Url,
}
