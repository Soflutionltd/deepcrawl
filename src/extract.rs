//! Turns fetched HTML into what an agent reads: title, description, markdown, links, images.

use std::collections::HashSet;

use dom_smoothie::Readability;
use dom_smoothie::dom_query::{Document, Matcher};
use html_to_markdown_rs::{
    CodeBlockStyle, ConversionOptions, HeadingStyle, PreprocessingPreset, convert,
};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("the page could not be converted to markdown: {0}")]
    Markdown(String),
}

#[derive(Debug, Clone, Copy)]
pub struct ExtractOptions {
    /// Keep the article and drop navigation, sidebars and footers when the page has an article.
    pub main_content_only: bool,
    pub include_links: bool,
    pub include_images: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extracted {
    pub title: String,
    pub description: String,
    pub markdown: String,
    pub links: Vec<String>,
    pub images: Vec<String>,
}

/// The most selectors `includeTags` or `excludeTags` may hold.
pub const MAX_TAGS: usize = 20;

/// The parts of a page a caller wants kept, or left out, before the page is converted.
pub struct Tags {
    include: Option<Matcher>,
    exclude: Option<Matcher>,
}

impl Tags {
    /// Reads the selectors asked for, so that a mistake is reported before any page is
    /// fetched. `None` when neither list holds anything.
    pub fn parse(include: &[String], exclude: &[String]) -> Result<Option<Self>, String> {
        let tags = Self {
            include: matcher("includeTags", include)?,
            exclude: matcher("excludeTags", exclude)?,
        };
        Ok((tags.include.is_some() || tags.exclude.is_some()).then_some(tags))
    }

    /// True when the caller said which parts are the content: no article is then looked for.
    pub fn names_the_content(&self) -> bool {
        self.include.is_some()
    }

    /// The page without what is excluded and, when parts are asked for, with those parts
    /// alone as its body, in the order of the page.
    pub fn apply(&self, html: &str) -> Result<String, String> {
        let document = Document::from(html);
        if let Some(exclude) = &self.exclude {
            document.select_matcher(exclude).remove();
        }
        if let Some(include) = &self.include {
            // Only what the page shows: its title and its base address stay where they are.
            let selection = document.select("body").select_matcher(include);
            let chosen: HashSet<_> = selection.nodes().iter().map(|node| node.id).collect();
            // A part inside another part that is kept is already there.
            let kept: String = selection
                .nodes()
                .iter()
                .filter(|node| {
                    !node
                        .ancestors(None)
                        .iter()
                        .any(|ancestor| chosen.contains(&ancestor.id))
                })
                .map(|node| node.html().to_string())
                .collect();
            if kept.is_empty() {
                return Err("includeTags matched nothing in the body of the page".to_owned());
            }
            document.select("body").set_html(kept);
        }
        Ok(document.html().to_string())
    }
}

/// One matcher for a list of CSS selectors, each checked on its own to name the wrong one.
fn matcher(name: &str, selectors: &[String]) -> Result<Option<Matcher>, String> {
    if selectors.len() > MAX_TAGS {
        return Err(format!(
            "{name} holds {} selectors, more than the {MAX_TAGS} one call takes",
            selectors.len()
        ));
    }
    for selector in selectors {
        if selector.trim().is_empty() || Matcher::new(selector.trim()).is_err() {
            return Err(format!("{name}: \"{selector}\" is not valid CSS"));
        }
    }
    if selectors.is_empty() {
        return Ok(None);
    }
    let all: Vec<&str> = selectors.iter().map(|selector| selector.trim()).collect();
    Matcher::new(&all.join(", "))
        .map(Some)
        .map_err(|_| format!("{name} is not valid CSS"))
}

pub fn extract(
    html: &str,
    page_url: &Url,
    options: ExtractOptions,
) -> Result<Extracted, ExtractError> {
    extract_with_html(html, page_url, options).map(|(extracted, _html)| extracted)
}

/// Like [`extract`], and also returns the cleaned HTML the markdown was made from:
/// the article when the page has one and it was asked for, the whole page otherwise.
pub fn extract_with_html(
    html: &str,
    page_url: &Url,
    options: ExtractOptions,
) -> Result<(Extracted, String), ExtractError> {
    let document = Document::from(html);

    let title = first_non_empty([
        document.select("title").first().text().trim().to_owned(),
        document.select("h1").first().text().trim().to_owned(),
    ]);
    let description = first_non_empty([
        meta_content(&document, "meta[name='description']"),
        meta_content(&document, "meta[property='og:description']"),
    ]);

    // Nothing here is text a reader sees; inline SVG and data: images would otherwise
    // come out as base64 blobs tens of thousands of characters long.
    document
        .select("script, style, noscript, iframe, template, svg, img[src^='data:']")
        .remove();

    // Relative addresses are read against the page's <base> when it declares one.
    let declared_base = document
        .select("base[href]")
        .first()
        .attr("href")
        .and_then(|href| page_url.join(href.trim()).ok());
    let page_url = declared_base.as_ref().unwrap_or(page_url);

    // Relative addresses are made absolute in the document itself, so the markdown,
    // the link list and the image list all agree.
    let links = absolutize(&document, "a[href]", "href", page_url);
    let mut images = absolutize(&document, "img[src]", "src", page_url);
    for lazy in document.select("img[data-src]").nodes() {
        if lazy.has_attr("src") {
            continue;
        }
        if let Some(resolved) = lazy
            .attr("data-src")
            .and_then(|source| resolve(&source, page_url))
        {
            lazy.set_attr("src", &resolved);
            images.push(resolved);
        }
    }
    // An address this long is a signed token, an avatar for instance: it stays in the
    // image list, and the text keeps what the image says, not where it is.
    for image in document.select("img[src]").nodes() {
        if image
            .attr("src")
            .is_none_or(|address| address.len() <= MAX_IMAGE_ADDRESS_IN_TEXT)
        {
            continue;
        }
        let said = image.attr("alt").unwrap_or_default();
        if said.trim().is_empty() {
            image.remove_from_parent();
        } else {
            image.replace_with_html(as_html_text(said.trim()));
        }
    }
    // Icon-only links have no text left once their SVG is gone: they stay in the link list only.
    for anchor in document.select("a[href]:not(:has(img))").nodes() {
        if anchor.text().trim().is_empty() {
            anchor.remove_from_parent();
        }
    }
    // Same for buttons: a close cross or an arrow is a control of the page, not its text.
    for button in document.select("button:not(:has(img))").nodes() {
        if !button.text().chars().any(char::is_alphanumeric) {
            button.remove_from_parent();
        }
    }

    let full_html = document.html().to_string();
    let whole_page = to_markdown(&full_html, options.main_content_only)?;
    let article = if options.main_content_only {
        match main_content(&full_html, page_url) {
            Some(article_html) => {
                let article = to_markdown(&article_html, true)?;
                is_the_main_content(&article, &whole_page).then_some((article, article_html))
            }
            None => None,
        }
    } else {
        None
    };
    let (markdown, cleaned) = article.unwrap_or((whole_page, full_html));

    let extracted = Extracted {
        title,
        description,
        markdown,
        links: if options.include_links {
            unique(links)
        } else {
            Vec::new()
        },
        images: if options.include_images {
            unique(images)
        } else {
            Vec::new()
        },
    };
    Ok((extracted, cleaned))
}

/// The article of the page, when the page reads as an article.
///
/// Listings, home pages and pricing tables are not articles: for those the
/// whole page is kept, which is why this returns `None` instead of an error.
fn main_content(html: &str, page_url: &Url) -> Option<String> {
    let mut readability = Readability::new(html, Some(page_url.as_str()), None).ok()?;
    if !readability.is_probably_readable() {
        return None;
    }
    let article = readability.parse().ok()?;
    let content = article.content.to_string();
    (!content.trim().is_empty()).then_some(content)
}

/// An image whose address is longer than this is written in the markdown as its description alone.
const MAX_IMAGE_ADDRESS_IN_TEXT: usize = 200;

/// An article this long is trusted as the content of its page.
const TRUSTED_ARTICLE_LENGTH: usize = 2000;
/// A shorter one must be at least this share of the page, as one part in N.
const ARTICLE_SHARE: usize = 4;

/// Guards against an "article" that is only a fragment of the page.
///
/// On a feed or a search page the article detector can settle on one small block,
/// a cookie notice for instance, and drop everything else. Losing the content is
/// worse than keeping some navigation, so a small article that is also a small
/// share of the page is not believed.
fn is_the_main_content(article: &str, whole_page: &str) -> bool {
    let article_length = article.chars().count();
    article_length >= TRUSTED_ARTICLE_LENGTH
        || article_length * ARTICLE_SHARE >= whole_page.chars().count()
}

fn to_markdown(html: &str, drop_navigation: bool) -> Result<String, ExtractError> {
    let mut options = ConversionOptions {
        heading_style: HeadingStyle::Atx,
        code_block_style: CodeBlockStyle::Backticks,
        bullets: "-".to_owned(),
        // Title and description are reported once, by the caller, not as a front matter block.
        extract_metadata: false,
        // Cells padded to line up cost characters and tell a reader of markdown nothing.
        compact_tables: true,
        ..Default::default()
    };
    options.preprocessing.enabled = true;
    options.preprocessing.preset = PreprocessingPreset::Standard;
    options.preprocessing.remove_navigation = drop_navigation;
    options.preprocessing.remove_forms = drop_navigation;

    let converted =
        convert(html, Some(options)).map_err(|error| ExtractError::Markdown(error.to_string()))?;
    Ok(collapse_blank_lines(
        converted.content.unwrap_or_default().trim(),
    ))
}

fn as_html_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn meta_content(document: &Document, selector: &str) -> String {
    document
        .select(selector)
        .first()
        .attr("content")
        .map(|content| content.trim().to_owned())
        .unwrap_or_default()
}

fn first_non_empty<const COUNT: usize>(candidates: [String; COUNT]) -> String {
    candidates
        .into_iter()
        .find(|candidate| !candidate.is_empty())
        .unwrap_or_default()
}

/// Rewrites `attribute` of every matching element to an absolute address and returns those addresses.
fn absolutize(document: &Document, selector: &str, attribute: &str, page_url: &Url) -> Vec<String> {
    let mut resolved_addresses = Vec::new();
    for node in document.select(selector).nodes() {
        if let Some(resolved) = node
            .attr(attribute)
            .and_then(|value| resolve(&value, page_url))
        {
            node.set_attr(attribute, &resolved);
            resolved_addresses.push(resolved);
        }
    }
    resolved_addresses
}

/// Absolute http(s) address of a link found on the page; anchors, scripts and other schemes are skipped.
fn resolve(reference: &str, page_url: &Url) -> Option<String> {
    let reference = reference.trim();
    if reference.is_empty() || reference.starts_with('#') {
        return None;
    }
    let resolved = page_url.join(reference).ok()?;
    matches!(resolved.scheme(), "http" | "https").then(|| resolved.into())
}

fn unique(addresses: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    addresses
        .into_iter()
        .filter(|address| seen.insert(address.clone()))
        .collect()
}

fn collapse_blank_lines(markdown: &str) -> String {
    let mut collapsed = String::with_capacity(markdown.len());
    let mut consecutive_blank_lines = 0;
    for line in markdown.lines() {
        if line.trim().is_empty() {
            consecutive_blank_lines += 1;
            if consecutive_blank_lines > 1 {
                continue;
            }
        } else {
            consecutive_blank_lines = 0;
        }
        collapsed.push_str(line.trim_end());
        collapsed.push('\n');
    }
    collapsed.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARTICLE: &str = r##"<!doctype html>
<html lang="en">
<head>
  <title>How tides work</title>
  <meta name="description" content="A short explanation of tides.">
</head>
<body>
  <nav><a href="/">Home</a> <a href="/about">About the site</a></nav>
  <article>
    <h1>How tides work</h1>
    <p>Tides are the rise and fall of sea levels caused by the combined effects of the gravitational forces exerted by the Moon and the Sun, and by the rotation of the Earth.</p>
    <p>Most coasts see two high tides and two low tides every lunar day, which lasts a little under twenty-five hours. The range between them changes with the phase of the Moon.</p>
    <p>Read the <a href="glossary#spring-tide">glossary entry on spring tides</a> or look at <a href="https://example.org/charts">the charts</a>.</p>
    <img src="/images/tide.png" alt="Tide chart">
    <img data-src="lazy.jpg" alt="Loaded later">
    <pre><code>high = mean + amplitude</code></pre>
  </article>
  <footer><a href="javascript:void(0)">Open menu</a> <a href="#top">Back to top</a> <a href="mailto:hello@example.org">Write to us</a></footer>
</body>
</html>"##;

    const LISTING: &str = r#"<html><head><meta name="viewport" content="width=device-width"><meta property="og:description" content="Latest items"></head>
<body><h1>Latest</h1><script>window.tracker = "loaded";</script>
<a href="/vote"><svg viewBox="0 0 10 10"><path d="M0 0L10 10"/></svg></a>
<img src="data:image/png;base64,iVBORw0KGgo=" alt="pixel">
<ul><li><a href="/a">First item</a></li><li><a href="/b">Second item</a></li><li><a href="/a">First item again</a></li></ul></body></html>"#;

    fn page_url() -> Url {
        Url::parse("https://example.org/guides/tides").expect("test address parses")
    }

    fn everything() -> ExtractOptions {
        ExtractOptions {
            main_content_only: true,
            include_links: true,
            include_images: true,
        }
    }

    #[test]
    fn an_article_keeps_its_text_and_loses_the_navigation() {
        let extracted = extract(ARTICLE, &page_url(), everything()).expect("the article converts");
        assert_eq!(extracted.title, "How tides work");
        assert_eq!(extracted.description, "A short explanation of tides.");
        assert!(
            extracted.markdown.contains("gravitational forces"),
            "{}",
            extracted.markdown
        );
        assert!(extracted.markdown.contains("```"), "{}", extracted.markdown);
        assert!(
            !extracted.markdown.contains("About the site"),
            "{}",
            extracted.markdown
        );
    }

    #[test]
    fn a_small_fragment_is_not_taken_for_the_content_of_a_long_page() {
        let notice = "We use cookies. ".repeat(20);
        let feed = "A post in the feed with its title and its first lines. ".repeat(400);
        assert!(!is_the_main_content(&notice, &feed));
        // A short article that is most of its page is the content.
        assert!(is_the_main_content(&notice, &notice.repeat(3)));
        // A long article is trusted even on a page several times its size.
        assert!(is_the_main_content(
            &"An article paragraph. ".repeat(120),
            &feed
        ));
    }

    #[test]
    fn a_feed_whose_detected_article_is_a_cookie_notice_keeps_its_posts() {
        let posts: String = (0..60)
            .map(|index| {
                format!(
                    "<div class=\"post\"><h3><a href=\"/post/{index}\">Post number {index} about borrowing</a></h3><span>42 comments</span></div>"
                )
            })
            .collect();
        let notice = "<article><p>This site uses cookies and similar technologies to keep the website running properly, to prevent fraud and abuse, and to monitor how the site is used and how it performs for its visitors.</p><p>If you accept all, cookies are also used to personalise recommendations, to measure the performance of campaigns, and to develop and improve new features and services for everyone.</p></article>";
        let html = format!(
            "<html><head><title>Feed</title></head><body><main>{posts}</main>{notice}</body></html>"
        );
        let extracted = extract(&html, &page_url(), everything()).expect("the feed converts");
        assert!(
            extracted
                .markdown
                .contains("Post number 59 about borrowing"),
            "{}",
            extracted.markdown
        );
    }

    #[test]
    fn links_and_images_are_absolute_and_listed_once() {
        let extracted = extract(ARTICLE, &page_url(), everything()).expect("the article converts");
        assert_eq!(
            extracted.links,
            [
                "https://example.org/",
                "https://example.org/about",
                "https://example.org/guides/glossary#spring-tide",
                "https://example.org/charts",
            ]
        );
        assert_eq!(
            extracted.images,
            [
                "https://example.org/images/tide.png",
                "https://example.org/guides/lazy.jpg"
            ]
        );
        assert!(
            extracted
                .markdown
                .contains("(https://example.org/guides/glossary#spring-tide)"),
            "{}",
            extracted.markdown
        );
    }

    #[test]
    fn relative_links_follow_the_base_of_the_page() {
        let html = r#"<html><head><base href="/docs/v2/"></head><body><p><a href="install">Install</a> <img src="logo.png" alt="Logo"></p></body></html>"#;
        let extracted = extract(html, &page_url(), everything()).expect("the page converts");
        assert_eq!(extracted.links, ["https://example.org/docs/v2/install"]);
        assert_eq!(extracted.images, ["https://example.org/docs/v2/logo.png"]);
    }

    #[test]
    fn the_whole_page_is_kept_on_request() {
        let options = ExtractOptions {
            main_content_only: false,
            ..everything()
        };
        let extracted = extract(ARTICLE, &page_url(), options).expect("the page converts");
        assert!(
            extracted.markdown.contains("About the site"),
            "{}",
            extracted.markdown
        );
        assert!(
            extracted.markdown.contains("gravitational forces"),
            "{}",
            extracted.markdown
        );
    }

    #[test]
    fn a_listing_is_not_mistaken_for_an_article() {
        let extracted = extract(LISTING, &page_url(), everything()).expect("the listing converts");
        assert_eq!(extracted.title, "Latest");
        assert_eq!(extracted.description, "Latest items");
        assert!(
            extracted
                .markdown
                .contains("[First item](https://example.org/a)"),
            "{}",
            extracted.markdown
        );
        assert!(
            extracted
                .markdown
                .contains("[Second item](https://example.org/b)"),
            "{}",
            extracted.markdown
        );
        assert_eq!(
            extracted.links,
            [
                "https://example.org/vote",
                "https://example.org/a",
                "https://example.org/b"
            ]
        );
    }

    #[test]
    fn scripts_inline_images_and_icon_links_leave_no_trace_in_the_markdown() {
        let extracted = extract(LISTING, &page_url(), everything()).expect("the listing converts");
        for noise in ["tracker", "base64", "svg", "/vote", "viewport", "---"] {
            assert!(
                !extracted.markdown.contains(noise),
                "{noise} found in:\n{}",
                extracted.markdown
            );
        }
        assert!(extracted.images.is_empty(), "{:?}", extracted.images);
    }

    #[test]
    fn tables_are_written_without_padding() {
        let html = "<html><body><table><tr><th>Label</th><th>Processor</th></tr>\
<tr><td>a-very-long-label-of-a-machine</td><td>4</td></tr><tr><td>b</td><td>2</td></tr></table></body></html>";
        let extracted = extract(html, &page_url(), everything()).expect("the table converts");
        assert!(
            extracted.markdown.contains("| b | 2 |"),
            "{}",
            extracted.markdown
        );
        assert!(!extracted.markdown.contains("  "), "{}", extracted.markdown);
    }

    #[test]
    fn controls_and_signed_image_addresses_stay_out_of_the_text() {
        let avatar = format!("https://example.org/avatar/{}", "t".repeat(400));
        let html = format!(
            "<html><body><h1>Package</h1><button>×</button><button>Install now</button>\
<button><img src=\"/thumb.jpg\" alt=\"The kitchen\"></button>\
<p>Kept by <a href=\"/~someone\"><img src=\"{avatar}\" alt=\"someone & co\"></a> and \
<img src=\"/logo.png\" alt=\"logo\">.</p></body></html>"
        );
        let extracted = extract(&html, &page_url(), everything()).expect("the page converts");
        assert!(!extracted.markdown.contains('×'), "{}", extracted.markdown);
        assert!(
            extracted.markdown.contains("Install now"),
            "{}",
            extracted.markdown
        );
        assert!(
            extracted
                .markdown
                .contains("[someone & co](https://example.org/~someone)"),
            "{}",
            extracted.markdown
        );
        assert!(
            extracted.markdown.contains("thumb.jpg"),
            "{}",
            extracted.markdown
        );
        assert!(
            !extracted.markdown.contains("tttt"),
            "{}",
            extracted.markdown
        );
        assert!(
            extracted.markdown.contains("logo.png"),
            "{}",
            extracted.markdown
        );
        assert!(extracted.images.contains(&avatar), "{:?}", extracted.images);
        assert!(
            extracted
                .links
                .contains(&"https://example.org/~someone".to_owned()),
            "{:?}",
            extracted.links
        );
    }

    #[test]
    fn links_and_images_can_be_left_out() {
        let options = ExtractOptions {
            main_content_only: true,
            include_links: false,
            include_images: false,
        };
        let extracted = extract(ARTICLE, &page_url(), options).expect("the article converts");
        assert!(extracted.links.is_empty());
        assert!(extracted.images.is_empty());
    }

    #[test]
    fn runs_of_blank_lines_are_collapsed() {
        assert_eq!(
            collapse_blank_lines("one  \n\n\n\ntwo\n\n\nthree\n"),
            "one\n\ntwo\n\nthree"
        );
    }

    const PARTS: &str = r#"<html><head><title>Shop</title></head><body>
        <nav class="menu"><a href="/">Home</a></nav>
        <main><section class="product"><h2>Lamp</h2><p class="price">12 €</p>
            <div class="ad">Buy more</div></section>
        <section class="product"><h2>Chair</h2><p class="price">40 €</p></section></main>
        <footer>Legal</footer></body></html>"#;

    fn selectors(list: &[&str]) -> Vec<String> {
        list.iter().map(|selector| (*selector).to_owned()).collect()
    }

    #[test]
    fn only_the_parts_asked_for_are_kept_without_what_is_excluded() {
        let tags = Tags::parse(&selectors(&[".product", ".price"]), &selectors(&[".ad"]))
            .expect("valid selectors")
            .expect("some tags");
        assert!(tags.names_the_content());
        let filtered = tags.apply(PARTS).expect("parts found");
        let page = Url::parse("https://example.org/shop").expect("an address");
        let options = ExtractOptions {
            main_content_only: false,
            include_links: true,
            include_images: false,
        };
        let (extracted, html) = extract_with_html(&filtered, &page, options).expect("a page");
        assert_eq!(extracted.title, "Shop");
        // A price inside a product that is kept is not written twice.
        assert_eq!(extracted.markdown, "## Lamp\n\n12 €\n\n## Chair\n\n40 €");
        assert!(extracted.links.is_empty());
        assert!(html.contains("<h2>Chair</h2>") && !html.contains("Legal"));
    }

    #[test]
    fn excluding_alone_keeps_the_rest_of_the_page() {
        let tags = Tags::parse(&[], &selectors(&["nav", "footer", ".ad"]))
            .expect("valid selectors")
            .expect("some tags");
        assert!(!tags.names_the_content());
        let filtered = tags.apply(PARTS).expect("a page");
        assert!(filtered.contains("Lamp") && filtered.contains("<title>Shop</title>"));
        assert!(!filtered.contains("Home") && !filtered.contains("Legal"));
        assert!(!filtered.contains("Buy more"));
    }

    #[test]
    fn selectors_are_checked_before_any_page_is_read() {
        assert!(Tags::parse(&[], &[]).expect("nothing asked").is_none());
        assert_eq!(
            Tags::parse(&selectors(&["main", "p["]), &[]).err(),
            Some("includeTags: \"p[\" is not valid CSS".to_owned())
        );
        assert_eq!(
            Tags::parse(&[], &selectors(&[" "])).err(),
            Some("excludeTags: \" \" is not valid CSS".to_owned())
        );
        assert!(Tags::parse(&vec!["p".to_owned(); MAX_TAGS + 1], &[]).is_err());
        let absent = Tags::parse(&selectors(&[".missing"]), &[])
            .expect("valid selectors")
            .expect("some tags");
        assert_eq!(
            absent.apply(PARTS),
            Err("includeTags matched nothing in the body of the page".to_owned())
        );
        // What the page declares about itself is not a part of its content.
        for outside in ["head", "title", "html", "body"] {
            let tags = Tags::parse(&selectors(&[outside]), &[])
                .expect("valid selectors")
                .expect("some tags");
            assert!(tags.apply(PARTS).is_err(), "{outside}");
        }
        let everything = Tags::parse(&selectors(&["*"]), &[])
            .expect("valid selectors")
            .expect("some tags");
        let kept = everything.apply(PARTS).expect("parts found");
        assert_eq!(kept.matches("<title>").count(), 1, "{kept}");
    }

    #[test]
    fn the_html_given_is_the_one_the_markdown_was_made_from() {
        let page = Url::parse("https://example.org/a/").expect("an address");
        let options = ExtractOptions {
            main_content_only: false,
            include_links: false,
            include_images: false,
        };
        let (extracted, html) = extract_with_html(
            r#"<html><body><script>track()</script><p>Read <a href="b">more</a></p></body></html>"#,
            &page,
            options,
        )
        .expect("a page");
        assert_eq!(extracted.markdown, "Read [more](https://example.org/a/b)");
        assert!(html.contains(r#"href="https://example.org/a/b""#) && !html.contains("track"));
    }
}
