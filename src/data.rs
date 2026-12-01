//! The data a page carries beside its text: what it declares about itself for search
//! engines and link previews, and the fields a caller points at with CSS selectors.
//!
//! Nothing here is guessed: every value is copied from the page as it was read.

use std::collections::BTreeMap;

use dom_smoothie::dom_query::{Document, Matcher};
use serde::Serialize;
use serde_json::Value;
use url::Url;

pub const MAX_FIELDS: usize = 30;
/// The most values one field keeps; the count of what was left out is reported.
pub const MAX_VALUES: usize = 200;
/// The most characters one value keeps.
const MAX_VALUE_CHARS: usize = 2000;
/// Attributes whose value is an address, made absolute like the links of a page.
const ADDRESS_ATTRIBUTES: [&str; 5] = ["href", "src", "action", "poster", "data-src"];
/// The `<meta>` names kept besides the prefixed families below.
const META_NAMES: [&str; 5] = ["description", "author", "keywords", "robots", "generator"];
const META_FAMILIES: [&str; 6] = [
    "og:", "twitter:", "article:", "product:", "book:", "profile:",
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FieldError {
    #[error("selectors holds {0} fields, more than the {MAX_FIELDS} one call reads")]
    TooMany(usize),
    #[error("the field \"{0}\" has an empty selector")]
    Empty(String),
    #[error("the selector of \"{field}\" is not valid CSS: {selector}")]
    Invalid { field: String, selector: String },
}

/// One field asked for: the elements to find, and what to copy from each.
pub struct Field {
    name: String,
    matcher: Matcher,
    /// The attribute to copy; the text of the element when `None`.
    attribute: Option<String>,
}

/// What was found on one page.
#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageData {
    /// Description, author, canonical address, language and the Open Graph and Twitter tags.
    pub meta: BTreeMap<String, String>,
    /// The schema.org blocks of the page, as it wrote them.
    pub json_ld: Vec<Value>,
    /// For each field asked for, one value per element found, in the order of the page:
    /// an element without text, or without the attribute, gives an empty value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, Vec<String>>>,
    /// What was cut or could not be read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// How many elements each field found on the page, kept or not.
    #[serde(skip)]
    pub found: BTreeMap<String, usize>,
}

/// Reads the fields a caller asked for, so that a mistake is reported before any page is fetched.
///
/// A selector is plain CSS; ending it with `@name` copies that attribute instead of the text,
/// as in `a.product@href`.
pub fn parse_fields(asked: &BTreeMap<String, String>) -> Result<Vec<Field>, FieldError> {
    if asked.len() > MAX_FIELDS {
        return Err(FieldError::TooMany(asked.len()));
    }
    asked
        .iter()
        .map(|(name, raw)| {
            let (selector, attribute) = split_attribute(raw.trim());
            if selector.is_empty() {
                return Err(FieldError::Empty(name.clone()));
            }
            let matcher = Matcher::new(selector).map_err(|_| FieldError::Invalid {
                field: name.clone(),
                selector: selector.to_owned(),
            })?;
            Ok(Field {
                name: name.clone(),
                matcher,
                // HTML attribute names are lower case once the page is parsed.
                attribute: attribute.map(str::to_lowercase),
            })
        })
        .collect()
}

/// True when the text is a CSS selector the pages can be searched with.
pub fn is_a_selector(selector: &str) -> bool {
    Matcher::new(selector).is_ok()
}

/// Splits `selector@attribute`. An `@` inside brackets or quotes belongs to the selector.
fn split_attribute(raw: &str) -> (&str, Option<&str>) {
    let Some(at) = raw.rfind('@') else {
        return (raw, None);
    };
    let name = &raw[at + 1..];
    let is_a_name = !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_:.".contains(character));
    if is_a_name {
        (raw[..at].trim_end(), Some(name))
    } else {
        (raw, None)
    }
}

pub fn read(html: &str, page_url: &Url, fields: Option<&[Field]>) -> PageData {
    let document = Document::from(html);
    let declared_base = document
        .select("base[href]")
        .first()
        .attr("href")
        .and_then(|href| page_url.join(href.trim()).ok());
    let base = declared_base.as_ref().unwrap_or(page_url);

    let mut data = PageData {
        meta: meta_of(&document, base),
        ..PageData::default()
    };

    let mut unreadable = 0;
    for script in document
        .select("script[type='application/ld+json']")
        .nodes()
    {
        match serde_json::from_str::<Value>(script.text().trim()) {
            Ok(block) => data.json_ld.push(block),
            Err(_) => unreadable += 1,
        }
    }
    if unreadable > 0 {
        data.notes.push(format!(
            "{unreadable} JSON-LD blocks of the page are not valid JSON and were left out"
        ));
    }

    if let Some(fields) = fields {
        let mut values = BTreeMap::new();
        for field in fields {
            let (kept, found) = values_of(&document, field, base);
            values.insert(field.name.clone(), kept);
            data.found.insert(field.name.clone(), found);
        }
        data.fields = Some(values);
    }
    data
}

fn meta_of(document: &Document, base: &Url) -> BTreeMap<String, String> {
    let mut meta = BTreeMap::new();
    for tag in document.select("meta[content]").nodes() {
        let Some(key) = tag.attr("property").or_else(|| tag.attr("name")) else {
            continue;
        };
        let key = key.trim().to_lowercase();
        let kept = META_NAMES.contains(&key.as_str())
            || META_FAMILIES.iter().any(|family| key.starts_with(family));
        let content = tag.attr("content").map(|content| shorten(&tidy(&content)));
        if let Some(content) = content.filter(|content| kept && !content.is_empty()) {
            // A page that repeats a tag means the first one.
            meta.entry(key).or_insert(content);
        }
    }
    let title = tidy(&document.select("title").first().text());
    if !title.is_empty() {
        meta.insert("title".to_owned(), title);
    }
    let canonical = document
        .select("link[rel='canonical'][href]")
        .first()
        .attr("href")
        .and_then(|href| base.join(href.trim()).ok());
    if let Some(canonical) = canonical {
        meta.insert("canonical".to_owned(), canonical.into());
    }
    if let Some(language) = document.select("html[lang]").first().attr("lang") {
        let language = language.trim();
        if !language.is_empty() {
            meta.insert("language".to_owned(), language.to_owned());
        }
    }
    meta
}

/// The first values of one field, and how many elements it found in all.
///
/// Only the values kept are read: on a page of nested elements, reading the text of
/// every match would copy the page once per element.
fn values_of(document: &Document, field: &Field, base: &Url) -> (Vec<String>, usize) {
    let matches = document.select_matcher(&field.matcher);
    let nodes = matches.nodes();
    let kept = nodes
        .iter()
        .take(MAX_VALUES)
        .map(|node| {
            let value = match &field.attribute {
                Some(attribute) => {
                    let value = node.attr(attribute).unwrap_or_default();
                    let value = value.trim();
                    let is_an_address =
                        !value.is_empty() && ADDRESS_ATTRIBUTES.contains(&attribute.as_str());
                    match base.join(value) {
                        Ok(address) if is_an_address => address.into(),
                        _ => value.to_owned(),
                    }
                }
                None => tidy(&node.text()),
            };
            shorten(&value)
        })
        .collect();
    (kept, nodes.len())
}

/// One line of text: runs of spaces and line breaks become a single space.
fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shorten(value: &str) -> String {
    if value.chars().count() <= MAX_VALUE_CHARS {
        return value.to_owned();
    }
    let kept: String = value.chars().take(MAX_VALUE_CHARS).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHOP: &str = r#"<html lang="fr"><head>
        <title>  Keyboards
          in stock </title>
        <base href="https://shop.example/catalog/">
        <link rel="canonical" href="/catalog/keyboards">
        <meta name="description" content="Mechanical keyboards.">
        <meta name="viewport" content="width=device-width">
        <meta property="og:title" content="Keyboards">
        <meta property="og:title" content="Second title">
        <meta name="twitter:card" content="summary">
        <script type="application/ld+json">{"@type":"Product","name":"K2","offers":{"price":"89.00"}}</script>
        <script type="application/ld+json">{ not json </script>
        </head><body>
        <article class="item"><h2> K2 </h2><span class="price">89,00 €</span><a href="k2">See</a><img src="/img/k2.png"></article>
        <article class="item"><h2>K8
            Pro</h2><span class="price">129,00 €</span><a href="https://other.example/k8">See</a></article>
        <article class="item"><h2></h2></article>
        <a href="mailto:sales@shop.example">Write</a>
        </body></html>"#;

    fn fields(asked: &[(&str, &str)]) -> Vec<Field> {
        let asked: BTreeMap<String, String> = asked
            .iter()
            .map(|(name, selector)| ((*name).to_owned(), (*selector).to_owned()))
            .collect();
        parse_fields(&asked).expect("the selectors are valid")
    }

    fn page() -> Url {
        Url::parse("https://shop.example/keyboards?page=1").expect("a valid address")
    }

    #[test]
    fn a_page_gives_what_it_declares_about_itself() {
        let data = read(SHOP, &page(), None);
        let meta: Vec<(&str, &str)> = data
            .meta
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            meta,
            [
                ("canonical", "https://shop.example/catalog/keyboards"),
                ("description", "Mechanical keyboards."),
                ("language", "fr"),
                ("og:title", "Keyboards"),
                ("title", "Keyboards in stock"),
                ("twitter:card", "summary"),
            ]
        );
        assert_eq!(
            data.json_ld,
            [json!({"@type":"Product","name":"K2","offers":{"price":"89.00"}})]
        );
        assert_eq!(data.fields, None);
        assert!(data.found.is_empty());
        assert_eq!(
            data.notes,
            ["1 JSON-LD blocks of the page are not valid JSON and were left out"]
        );
    }

    #[test]
    fn fields_are_read_in_the_order_of_the_page_as_text_or_as_an_attribute() {
        let asked = fields(&[
            ("names", "article.item h2"),
            ("prices", ".item .price"),
            ("links", "article.item a@HREF"),
            ("pictures", "img@src"),
            ("mail", "a[href^='mailto:sales@shop']"),
            ("nothing", "table td"),
        ]);
        let found = read(SHOP, &page(), Some(&asked))
            .fields
            .expect("fields were asked for");
        let of = |name: &str| found[name].iter().map(String::as_str).collect::<Vec<_>>();
        // One value per element, so that fields read side by side stay in step.
        assert_eq!(of("names"), ["K2", "K8 Pro", ""]);
        assert_eq!(of("prices"), ["89,00 €", "129,00 €"]);
        // Relative addresses follow the <base> of the page, like its links.
        assert_eq!(
            of("links"),
            [
                "https://shop.example/catalog/k2",
                "https://other.example/k8"
            ]
        );
        assert_eq!(of("pictures"), ["https://shop.example/img/k2.png"]);
        assert_eq!(of("mail"), ["Write"]);
        assert!(of("nothing").is_empty());
    }

    #[test]
    fn a_mistake_in_the_fields_is_said_before_any_page_is_read() {
        let asked = |name: &str, selector: &str| {
            parse_fields(&BTreeMap::from([(name.to_owned(), selector.to_owned())])).err()
        };
        assert_eq!(
            asked("price", "  "),
            Some(FieldError::Empty("price".to_owned()))
        );
        assert_eq!(
            asked("price", "@href"),
            Some(FieldError::Empty("price".to_owned()))
        );
        assert_eq!(
            asked("price", "div >> span"),
            Some(FieldError::Invalid {
                field: "price".to_owned(),
                selector: "div >> span".to_owned()
            })
        );
        let many: BTreeMap<String, String> = (0..=MAX_FIELDS)
            .map(|number| (format!("field{number}"), "p".to_owned()))
            .collect();
        assert_eq!(parse_fields(&many).err(), Some(FieldError::TooMany(31)));
    }

    #[test]
    fn long_lists_and_long_values_are_cut() {
        let rows: String = (0..250).map(|row| format!("<li>row {row}</li>")).collect();
        let long = "x".repeat(MAX_VALUE_CHARS + 50);
        let html = format!(
            "<meta property=\"og:description\" content=\"{long}\"><ul>{rows}</ul><p>{long}</p>"
        );
        let asked = fields(&[("rows", "li"), ("text", "p")]);
        let data = read(&html, &page(), Some(&asked));
        assert_eq!(data.found["rows"], 250);
        assert_eq!(data.found["text"], 1);
        let found = data.fields.expect("fields were asked for");
        assert_eq!(found["rows"].len(), MAX_VALUES);
        assert_eq!(found["text"][0].chars().count(), MAX_VALUE_CHARS + 1);
        assert_eq!(
            data.meta["og:description"].chars().count(),
            MAX_VALUE_CHARS + 1
        );
    }
}
