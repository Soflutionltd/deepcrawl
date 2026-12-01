//! Turns fetched HTML into what an agent reads: title, description, markdown, links, images.

use std::collections::HashSet;

use dom_smoothie::Readability;
use dom_smoothie::dom_query::Document;
use html_to_markdown_rs::{
    CodeBlockStyle, ConversionOptions, HeadingStyle, PreprocessingPreset, convert,
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    pub title: String,
    pub description: String,
    pub markdown: String,
    pub links: Vec<String>,
    pub images: Vec<String>,
}

pub fn extract(
    html: &str,
    page_url: &Url,
    options: ExtractOptions,
) -> Result<Extracted, ExtractError> {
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

    // Relative addresses are made absolute in the document itself, so the markdown,
    // the link list and the image list all agree.
    let links = absolutize(&document, "a[href]", "href", page_url);
    // Icon-only links have no text left once their SVG is gone: they stay in the link list only.
    for anchor in document.select("a[href]:not(:has(img))").nodes() {
        if anchor.text().trim().is_empty() {
            anchor.remove_from_parent();
        }
    }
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

    let full_html = document.html().to_string();
    let content_html = if options.main_content_only {
        main_content(&full_html, page_url).unwrap_or(full_html)
    } else {
        full_html
    };

    Ok(Extracted {
        title,
        description,
        markdown: to_markdown(&content_html, options.main_content_only)?,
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
    })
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

fn to_markdown(html: &str, drop_navigation: bool) -> Result<String, ExtractError> {
    let mut options = ConversionOptions {
        heading_style: HeadingStyle::Atx,
        code_block_style: CodeBlockStyle::Backticks,
        bullets: "-".to_owned(),
        // Title and description are reported once, by the caller, not as a front matter block.
        extract_metadata: false,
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
}
