//! Web search without an API key: the result page of a search engine, read like any
//! other page and turned into titles, addresses and excerpts.
//!
//! Search engines do not promise this page to programs. DuckDuckGo is the one asked:
//! measured against Bing, which answers a program with results that ignore the query,
//! and Brave, which hides the addresses of its results. It answers a plain request,
//! then asks for proof of a browser, which is when the page is read through Chrome.
//! A refusal is reported as one: a search turned away is never passed off as empty.

use dom_smoothie::dom_query::Document;
use url::Url;

use crate::fetch::http::Fetched;
use crate::fetch::ladder::Ladder;

pub const MAX_RESULTS: usize = 10;
pub const MAX_QUERY_CHARS: usize = 400;
const ENGINE: &str = "duckduckgo";

/// One result of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub excerpt: String,
}

/// The results of a search, and the engine that gave them.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub engine: &'static str,
    pub hits: Vec<Hit>,
}

/// A language and a country, as `fr-FR`: where the results should come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Market {
    language: String,
    country: String,
}

impl Market {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let wrong = || format!("market must look like \"fr-FR\" or \"en-US\", got \"{raw}\"");
        let (language, country) = raw.trim().split_once('-').ok_or_else(wrong)?;
        let letters =
            |part: &str| part.len() == 2 && part.chars().all(|letter| letter.is_ascii_alphabetic());
        if !letters(language) || !letters(country) {
            return Err(wrong());
        }
        Ok(Self {
            language: language.to_ascii_lowercase(),
            country: country.to_ascii_uppercase(),
        })
    }
}

/// Searches the web. `Ok` with no hit is a search that found nothing; a search that
/// could not be made is an error saying what each way of asking answered.
pub async fn search(
    ladder: &Ladder,
    query: &str,
    market: Option<&Market>,
    max_results: usize,
) -> Result<Found, String> {
    let address = duckduckgo_address(query, market);
    let found = |mut hits: Vec<Hit>| {
        hits.truncate(max_results);
        Found {
            engine: ENGINE,
            hits,
        }
    };

    let plain = match ladder.http().fetch_any(&address).await {
        Ok(Fetched::Page(page)) => read_duckduckgo(&page.html),
        Ok(Fetched::Pdf { .. }) => Err("answered with a document".to_owned()),
        Err(error) => Err(error.to_string()),
    };
    let refusal = match plain {
        Ok(hits) => return Ok(found(hits)),
        Err(refusal) => refusal,
    };
    // Turned away as a program: the same page is asked for by a browser.
    let through_chrome = match ladder.chrome_html(&address).await {
        Ok(html) => read_duckduckgo(&html),
        Err(error) => Err(error),
    };
    match through_chrome {
        Ok(hits) => Ok(found(hits)),
        Err(second) => Err(format!(
            "{ENGINE} could not be searched for \"{query}\" (plain request: {refusal}; chrome: {second})"
        )),
    }
}

fn duckduckgo_address(query: &str, market: Option<&Market>) -> Url {
    let mut address = Url::parse("https://html.duckduckgo.com/html/").expect("a constant address");
    {
        let mut pairs = address.query_pairs_mut();
        pairs.append_pair("q", query);
        if let Some(market) = market {
            // DuckDuckGo names a region by its country first.
            pairs.append_pair(
                "kl",
                &format!("{}-{}", market.country.to_lowercase(), market.language),
            );
        }
    }
    address
}

/// Results of the HTML page of DuckDuckGo, which also links through its own redirector.
fn read_duckduckgo(html: &str) -> Result<Vec<Hit>, String> {
    let document = Document::from(html);
    let hits: Vec<Hit> = document
        .select("div.result:not(.result--ad)")
        .iter()
        .filter_map(|result| {
            let link = result.select("a.result__a").first();
            let url = duckduckgo_target(&link.attr("href")?)?;
            Some(hit(
                &link.text(),
                url,
                &result.select(".result__snippet").first().text(),
            ))
        })
        .collect();
    if hits.is_empty()
        && !document
            .select(".anomaly-modal__title, #challenge-form")
            .is_empty()
    {
        return Err("asked to prove the request does not come from a program".to_owned());
    }
    // An empty search is only believed when the page says so: a page of results none of
    // which could be read means the page changed, not that nothing was found.
    if hits.is_empty() && document.select(".no-results").is_empty() {
        return Err(if document.select(".result").is_empty() {
            "the page is not a list of results".to_owned()
        } else {
            "the page lists results, but none could be read".to_owned()
        });
    }
    Ok(unique(hits))
}

fn duckduckgo_target(href: &str) -> Option<String> {
    let base = Url::parse("https://duckduckgo.com/").expect("a constant address");
    let link = base.join(href).ok()?;
    let through_redirector = link
        .host_str()
        .is_some_and(|host| host.ends_with("duckduckgo.com"))
        && link.path() == "/l/";
    if !through_redirector {
        return is_a_result(&link).then(|| link.into());
    }
    let (_, target) = link.query_pairs().find(|(name, _)| name == "uddg")?;
    let target = Url::parse(&target).ok()?;
    is_a_result(&target).then(|| target.into())
}

/// True for an address a result can point at: a page on the web.
fn is_a_result(address: &Url) -> bool {
    matches!(address.scheme(), "http" | "https") && address.host_str().is_some()
}

fn hit(title: &str, url: String, excerpt: &str) -> Hit {
    let tidy = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    Hit {
        title: tidy(title),
        url,
        excerpt: tidy(excerpt),
    }
}

/// The hits without the addresses given twice, in their order.
fn unique(hits: Vec<Hit>) -> Vec<Hit> {
    let mut seen = std::collections::HashSet::new();
    hits.into_iter()
        .filter(|hit| seen.insert(hit.url.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUCKDUCKGO: &str = r#"<html><body><div id="links" class="results">
        <div class="result results_links results_links_deep result--ad"><h2 class="result__title">
            <a class="result__a" href="//duckduckgo.com/y.js?ad_domain=ads.example">An advertisement</a></h2></div>
        <div class="result results_links results_links_deep web-result"><h2 class="result__title">
            <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.scrapingbee.com%2Fblog%2Fweb%2Dscraping%2Drust%2F&amp;rut=abc">Web Scraping
              with Rust</a></h2>
            <a class="result__snippet" href="//duckduckgo.com/l/?uddg=x">Learn how to <b>scrape</b> with Rust.</a></div>
        <div class="result results_links web-result"><h2 class="result__title">
            <a class="result__a" href="https://example.org/direct">Direct link</a></h2></div>
        <div class="result results_links web-result"><h2 class="result__title">
            <a class="result__a" href="https://example.org/direct">The same address again</a></h2></div>
        <div class="result results_links web-result"><h2 class="result__title">
            <a class="result__a" href="javascript:void(0)">Not a page</a></h2></div>
        </div></body></html>"#;

    #[test]
    fn results_are_read_with_their_real_addresses_and_without_advertisements() {
        assert_eq!(
            read_duckduckgo(DUCKDUCKGO),
            Ok(vec![
                Hit {
                    title: "Web Scraping with Rust".to_owned(),
                    url: "https://www.scrapingbee.com/blog/web-scraping-rust/".to_owned(),
                    excerpt: "Learn how to scrape with Rust.".to_owned(),
                },
                Hit {
                    title: "Direct link".to_owned(),
                    url: "https://example.org/direct".to_owned(),
                    excerpt: String::new(),
                },
            ])
        );
    }

    #[test]
    fn a_page_that_is_not_a_list_of_results_is_a_refusal_not_an_empty_search() {
        assert_eq!(
            read_duckduckgo(
                r#"<html><body><form id="challenge-form"></form><div class="anomaly-modal__title">Unfortunately, bots use DuckDuckGo too.</div></body></html>"#
            ),
            Err("asked to prove the request does not come from a program".to_owned())
        );
        assert_eq!(
            read_duckduckgo("<html><body><p>Sign in</p></body></html>"),
            Err("the page is not a list of results".to_owned())
        );
        assert_eq!(
            read_duckduckgo(
                r#"<html><body><div class="result web-result"><a class="renamed" href="https://example.org/">A result</a></div></body></html>"#
            ),
            Err("the page lists results, but none could be read".to_owned())
        );
        // A real page of results that has none is an empty search.
        assert_eq!(
            read_duckduckgo(
                r#"<html><body><div class="no-results">No results.</div></body></html>"#
            ),
            Ok(Vec::new())
        );
    }

    #[test]
    fn a_search_is_asked_in_the_market_given() {
        let france = Market::parse(" FR-fr ").expect("a market");
        assert_eq!(
            duckduckgo_address("prix iphone & co", Some(&france)).as_str(),
            "https://html.duckduckgo.com/html/?q=prix+iphone+%26+co&kl=fr-fr"
        );
        assert_eq!(
            duckduckgo_address("rust", None).as_str(),
            "https://html.duckduckgo.com/html/?q=rust"
        );
        for wrong in ["france", "fr", "fr-FRA", "f1-FR", ""] {
            assert!(Market::parse(wrong).is_err(), "{wrong}");
        }
    }
}
