//! Web search without an API key: the result page of a search engine, read like any
//! other page and turned into titles, addresses and excerpts.
//!
//! Search engines do not promise this page to programs. DuckDuckGo is the one asked:
//! measured against Bing, which answers a program with results that ignore the query,
//! and Brave, which hides the addresses of its results. It answers a plain request,
//! then asks for proof of a browser, which is when the page is read through Chrome.
//! A refusal is reported as one: a search turned away is never passed off as empty.
//!
//! News are asked of Bing instead, which publishes them as a feed made for programs:
//! each entry carries its date and the name of the publication.

use dom_smoothie::dom_query::Document;
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, Event};
use url::Url;

use crate::fetch::http::Fetched;
use crate::fetch::ladder::Ladder;

pub const MAX_RESULTS: usize = 10;
pub const MAX_QUERY_CHARS: usize = 400;
const ENGINE: &str = "duckduckgo";
const NEWS_ENGINE: &str = "bing news";
/// The most characters kept of the publication and of the date of a news entry.
const MAX_ORIGIN_CHARS: usize = 80;

/// One result of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub excerpt: String,
    /// The day a news entry was published, as `2026-11-14`; empty for a web result.
    pub published: String,
    /// The publication a news entry comes from; empty for a web result.
    pub source: String,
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

/// How recent the results must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recency {
    Day,
    Week,
    Month,
    Year,
}

impl Recency {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "day" => Ok(Self::Day),
            "week" => Ok(Self::Week),
            "month" => Ok(Self::Month),
            "year" => Ok(Self::Year),
            _ => Err(format!(
                "recency must be \"day\", \"week\", \"month\" or \"year\", got \"{raw}\""
            )),
        }
    }
}

/// One search, as it was asked.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    pub query: &'a str,
    pub market: Option<&'a Market>,
    pub recency: Option<Recency>,
    /// News entries instead of web pages.
    pub news: bool,
    pub max_results: usize,
}

/// Searches the web. `Ok` with no hit is a search that found nothing; a search that
/// could not be made is an error saying what each way of asking answered.
pub async fn search(ladder: &Ladder, asked: &Asked<'_>) -> Result<Found, String> {
    let mut found = if asked.news {
        news(ladder, asked).await?
    } else {
        web(ladder, asked).await?
    };
    found.hits.truncate(asked.max_results);
    Ok(found)
}

async fn news(ladder: &Ladder, asked: &Asked<'_>) -> Result<Found, String> {
    let address = bing_news_address(asked.query, asked.market, asked.recency)?;
    let refused = |reason: String| {
        format!(
            "{NEWS_ENGINE} could not be searched for \"{}\" ({reason})",
            asked.query
        )
    };
    let feed = ladder
        .http()
        .fetch_raw(&address)
        .await
        .map(|(feed, _)| feed)
        .map_err(|error| refused(error.to_string()))?;
    let hits = read_bing_news(&String::from_utf8_lossy(&feed)).map_err(refused)?;
    Ok(Found {
        engine: NEWS_ENGINE,
        hits,
    })
}

async fn web(ladder: &Ladder, asked: &Asked<'_>) -> Result<Found, String> {
    let query = asked.query;
    let address = duckduckgo_address(query, asked.market, asked.recency);
    let found = |hits: Vec<Hit>| Found {
        engine: ENGINE,
        hits,
    };

    let plain = match ladder.http().fetch_any(&address).await {
        Ok(Fetched::Page(page)) => read_duckduckgo(&page.html),
        Ok(Fetched::Pdf { .. } | Fetched::Office { .. }) => {
            Err("answered with a document".to_owned())
        }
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

fn duckduckgo_address(query: &str, market: Option<&Market>, recency: Option<Recency>) -> Url {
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
        if let Some(recency) = recency {
            pairs.append_pair(
                "df",
                match recency {
                    Recency::Day => "d",
                    Recency::Week => "w",
                    Recency::Month => "m",
                    Recency::Year => "y",
                },
            );
        }
    }
    address
}

/// The news feed of Bing. It has no filter for a year: asking for one is refused rather
/// than answered with news of any age.
fn bing_news_address(
    query: &str,
    market: Option<&Market>,
    recency: Option<Recency>,
) -> Result<Url, String> {
    let interval = match recency {
        None => None,
        Some(Recency::Day) => Some("7"),
        Some(Recency::Week) => Some("8"),
        Some(Recency::Month) => Some("9"),
        Some(Recency::Year) => {
            return Err(
                "news can be limited to the last day, week or month, not to the last year"
                    .to_owned(),
            );
        }
    };
    let mut address = Url::parse("https://www.bing.com/news/search").expect("a constant address");
    {
        let mut pairs = address.query_pairs_mut();
        pairs.append_pair("q", query);
        pairs.append_pair("format", "rss");
        if let Some(market) = market {
            pairs.append_pair("setmkt", &format!("{}-{}", market.language, market.country));
        }
        if let Some(interval) = interval {
            pairs.append_pair("qft", &format!("interval=\"{interval}\""));
        }
    }
    Ok(address)
}

/// The parts of a feed entry that are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Title,
    Link,
    Description,
    Published,
    Source,
}

#[derive(Default)]
struct Entry {
    title: String,
    link: String,
    description: String,
    published: String,
    source: String,
}

impl Entry {
    fn part(&mut self, part: Part) -> &mut String {
        match part {
            Part::Title => &mut self.title,
            Part::Link => &mut self.link,
            Part::Description => &mut self.description,
            Part::Published => &mut self.published,
            Part::Source => &mut self.source,
        }
    }

    fn into_hit(self) -> Option<Hit> {
        let url = bing_news_target(self.link.trim())?;
        // A description may carry markup: only its text is an excerpt.
        let description = Document::from(self.description.as_str());
        description.select("script, style").remove();
        let excerpt = description.select("body").text();
        let short = |text: String| text.chars().take(MAX_ORIGIN_CHARS).collect();
        let mut hit = hit(&self.title, url, &excerpt);
        hit.published = short(day_of(&self.published));
        hit.source = short(self.source.split_whitespace().collect::<Vec<_>>().join(" "));
        Some(hit)
    }
}

/// Entries of the news feed of Bing, which also links through its own redirector.
fn read_bing_news(feed: &str) -> Result<Vec<Hit>, String> {
    let not_a_feed = |error: quick_xml::Error| format!("the answer is not a feed ({error})");
    let mut reader = Reader::from_str(feed);
    let mut is_feed = false;
    let mut is_whole = false;
    let mut entry: Option<Entry> = None;
    let mut part: Option<Part> = None;
    let mut hits = Vec::new();
    loop {
        let event = reader.read_event().map_err(not_a_feed)?;
        // The text of the part being read: text, CDATA and entity references arrive apart.
        let written = entry
            .as_mut()
            .and_then(|entry| part.map(|part| entry.part(part)));
        match event {
            Event::Start(element) => match element.name().as_ref() {
                b"rss" => is_feed = true,
                b"item" => entry = Some(Entry::default()),
                b"title" => part = Some(Part::Title),
                b"link" => part = Some(Part::Link),
                b"description" => part = Some(Part::Description),
                b"pubDate" => part = Some(Part::Published),
                b"News:Source" => part = Some(Part::Source),
                _ => part = None,
            },
            Event::Text(text) => {
                if let Some(written) = written {
                    written.push_str(&text.decode().map_err(|error| not_a_feed(error.into()))?);
                }
            }
            Event::CData(text) => {
                if let Some(written) = written {
                    written.push_str(&text.decode().map_err(|error| not_a_feed(error.into()))?);
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(written) = written {
                    written.push_str(&referenced(&reference).map_err(not_a_feed)?);
                }
            }
            Event::End(element) => {
                part = None;
                match element.name().as_ref() {
                    b"item" => hits.extend(entry.take().and_then(Entry::into_hit)),
                    b"rss" => is_whole = true,
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !is_feed {
        return Err("the answer is not a feed".to_owned());
    }
    // A feed that stops before its end may have lost entries: it is not an empty search.
    if !is_whole {
        return Err("the feed is cut short".to_owned());
    }
    Ok(unique(hits))
}

/// What an entity reference stands for. One that XML does not define is kept as written.
fn referenced(reference: &BytesRef<'_>) -> Result<String, quick_xml::Error> {
    if let Some(character) = reference.resolve_char_ref()? {
        return Ok(character.to_string());
    }
    let name = reference.decode()?;
    Ok(match resolve_predefined_entity(&name) {
        Some(resolved) => resolved.to_owned(),
        None => format!("&{name};"),
    })
}

fn bing_news_target(link: &str) -> Option<String> {
    let link = Url::parse(link).ok()?;
    let through_redirector = link
        .host_str()
        .is_some_and(|host| host == "bing.com" || host.ends_with(".bing.com"))
        && link.path().ends_with("/apiclick.aspx");
    if !through_redirector {
        return is_a_result(&link).then(|| link.into());
    }
    let (_, target) = link.query_pairs().find(|(name, _)| name == "url")?;
    let target = Url::parse(&target).ok()?;
    is_a_result(&target).then(|| target.into())
}

/// The day of a feed date such as `Sat, 14 Nov 2026 06:50:00 GMT`, as `2026-11-14`.
/// A date written another way is kept as it is.
fn day_of(published: &str) -> String {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let words: Vec<&str> = published.split_whitespace().collect();
    let read = || {
        let [_, day, month, year, ..] = words.as_slice() else {
            return None;
        };
        let day: u8 = day.parse().ok().filter(|day| (1..=31).contains(day))?;
        let month = MONTHS
            .iter()
            .position(|name| month.eq_ignore_ascii_case(name))?;
        let year: u16 = year.parse().ok().filter(|year| *year >= 1000)?;
        Some(format!("{year}-{:02}-{day:02}", month + 1))
    };
    read().unwrap_or_else(|| words.join(" "))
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
        published: String::new(),
        source: String::new(),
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
                hit(
                    "Web Scraping with Rust",
                    "https://www.scrapingbee.com/blog/web-scraping-rust/".to_owned(),
                    "Learn how to scrape with Rust.",
                ),
                hit("Direct link", "https://example.org/direct".to_owned(), ""),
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
            duckduckgo_address("prix iphone & co", Some(&france), None).as_str(),
            "https://html.duckduckgo.com/html/?q=prix+iphone+%26+co&kl=fr-fr"
        );
        assert_eq!(
            duckduckgo_address("rust", None, None).as_str(),
            "https://html.duckduckgo.com/html/?q=rust"
        );
        assert_eq!(
            duckduckgo_address("rust", None, Some(Recency::Week)).as_str(),
            "https://html.duckduckgo.com/html/?q=rust&df=w"
        );
        for wrong in ["france", "fr", "fr-FRA", "f1-FR", ""] {
            assert!(Market::parse(wrong).is_err(), "{wrong}");
        }
    }

    const BING_NEWS: &str = r#"<?xml version="1.0" encoding="utf-8" ?><rss version="2.0" xmlns:News="https://www.bing.com/news/search?q=rust&amp;format=rss"><channel><title>rust - BingNews</title><link>https://www.bing.com/news/search?q=rust&amp;format=rss</link><description>Search results</description><image><url>http://www.bing.com/rsslogo.gif</url><title>rust</title><link>https://www.bing.com/news/search?q=rust</link></image>
        <item><title>Rust 1.100 &amp; Cargo: what&#39;s new</title><link>http://www.bing.com/news/apiclick.aspx?ref=FexRss&amp;aid=&amp;url=https%3a%2f%2fexample.org%2frust-1-100%3fa%3d1&amp;c=77&amp;mkt=fr-fr</link><description>The release <![CDATA[<b>stabilizes</b><script>track()</script>]]> two   features.</description><pubDate>Sat, 14 Nov 2026 06:50:00 GMT</pubDate><News:Source>Example  News</News:Source><News:Image>http://www.bing.com/th?id=1</News:Image></item>
        <item><title>A direct entry</title><link>https://example.org/direct</link><pubDate>yesterday</pubDate></item>
        <item><title>The same address again</title><link>https://example.org/direct</link></item>
        <item><title>Not a page</title><link>javascript:void(0)</link></item>
        </channel></rss>"#;

    #[test]
    fn news_are_read_with_their_real_address_their_day_and_their_source() {
        assert_eq!(
            read_bing_news(BING_NEWS),
            Ok(vec![
                Hit {
                    title: "Rust 1.100 & Cargo: what's new".to_owned(),
                    url: "https://example.org/rust-1-100?a=1".to_owned(),
                    excerpt: "The release stabilizes two features.".to_owned(),
                    published: "2026-11-14".to_owned(),
                    source: "Example News".to_owned(),
                },
                Hit {
                    title: "A direct entry".to_owned(),
                    url: "https://example.org/direct".to_owned(),
                    excerpt: String::new(),
                    published: "yesterday".to_owned(),
                    source: String::new(),
                },
            ])
        );
    }

    #[test]
    fn an_answer_that_is_not_a_feed_is_a_refusal_not_a_search_without_news() {
        assert_eq!(
            read_bing_news("<html><body><p>Verify you are human</p></body></html>"),
            Err("the answer is not a feed".to_owned())
        );
        assert!(read_bing_news("<rss><channel><item></rss>").is_err());
        assert_eq!(
            read_bing_news("<rss><channel><item><title>Cut"),
            Err("the feed is cut short".to_owned())
        );
        // A real feed that has no entry is a search without news.
        assert_eq!(
            read_bing_news(r#"<rss version="2.0"><channel><title>x</title></channel></rss>"#),
            Ok(Vec::new())
        );
    }

    #[test]
    fn news_are_asked_in_the_market_and_for_the_days_given() {
        let france = Market::parse("fr-FR").expect("a market");
        assert_eq!(
            bing_news_address("rust & co", Some(&france), Some(Recency::Week))
                .expect("an address")
                .as_str(),
            "https://www.bing.com/news/search?q=rust+%26+co&format=rss&setmkt=fr-FR&qft=interval%3D%228%22"
        );
        assert_eq!(
            bing_news_address("rust", None, None)
                .expect("an address")
                .as_str(),
            "https://www.bing.com/news/search?q=rust&format=rss"
        );
        assert!(bing_news_address("rust", None, Some(Recency::Year)).is_err());
        assert_eq!(Recency::parse(" Week "), Ok(Recency::Week));
        assert!(Recency::parse("hour").is_err());
    }
}
