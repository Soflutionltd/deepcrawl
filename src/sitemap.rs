//! Reads sitemap files: the list of pages a site publishes about itself.

use std::io::Read;

use flate2::read::GzDecoder;
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::Event;

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
/// The sitemap protocol caps a file at 50 MB once decompressed; anything past this is not a sitemap.
const MAX_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SitemapError {
    #[error("not valid gzip ({0})")]
    Gzip(String),
    #[error("larger than {} MB once decompressed", MAX_DECOMPRESSED_BYTES / 1024 / 1024)]
    TooLarge,
    #[error("not valid XML ({0})")]
    Xml(String),
    #[error("no page and no sitemap listed")]
    Nothing,
}

/// What one sitemap file lists: pages, or other sitemap files when it is an index.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sitemap {
    pub pages: Vec<String>,
    pub sitemaps: Vec<String>,
}

/// Which list the `<loc>` being read belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parent {
    Page,
    Sitemap,
}

/// Parses a sitemap as the server sent it, gzip-compressed or not.
pub fn parse(bytes: &[u8]) -> Result<Sitemap, SitemapError> {
    let text = if bytes.starts_with(&GZIP_MAGIC) {
        gunzip(bytes)?
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };

    let mut reader = Reader::from_str(&text);
    let mut sitemap = Sitemap::default();
    let mut parent = None;
    // The address being read: text, CDATA and entity references arrive as separate events.
    let mut address: Option<String> = None;
    loop {
        let event = reader
            .read_event()
            .map_err(|error| SitemapError::Xml(error.to_string()))?;
        match event {
            Event::Start(element) => match element.name().as_ref() {
                b"url" => parent = Some(Parent::Page),
                b"sitemap" => parent = Some(Parent::Sitemap),
                // Exactly `loc`: `image:loc` and `video:player_loc` are assets, not pages.
                b"loc" => address = Some(String::new()),
                _ => {}
            },
            Event::Text(text) => {
                if let Some(address) = address.as_mut() {
                    let decoded = text
                        .decode()
                        .map_err(|error| SitemapError::Xml(error.to_string()))?;
                    address.push_str(&decoded);
                }
            }
            Event::CData(data) => {
                if let Some(address) = address.as_mut() {
                    let decoded = data
                        .decode()
                        .map_err(|error| SitemapError::Xml(error.to_string()))?;
                    address.push_str(&decoded);
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(address) = address.as_mut() {
                    let character = reference
                        .resolve_char_ref()
                        .map_err(|error| SitemapError::Xml(error.to_string()))?;
                    match character {
                        Some(character) => address.push(character),
                        None => {
                            let name = reference
                                .decode()
                                .map_err(|error| SitemapError::Xml(error.to_string()))?;
                            let resolved = resolve_predefined_entity(&name).ok_or_else(|| {
                                SitemapError::Xml(format!("unknown entity &{name};"))
                            })?;
                            address.push_str(resolved);
                        }
                    }
                }
            }
            Event::End(element) => match element.name().as_ref() {
                b"loc" => {
                    let finished = address.take().unwrap_or_default();
                    let finished = finished.trim();
                    if !finished.is_empty() {
                        match parent {
                            Some(Parent::Sitemap) => sitemap.sitemaps.push(finished.to_owned()),
                            Some(Parent::Page) => sitemap.pages.push(finished.to_owned()),
                            None => {}
                        }
                    }
                }
                b"url" | b"sitemap" => parent = None,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }

    if sitemap.pages.is_empty() && sitemap.sitemaps.is_empty() {
        return Err(SitemapError::Nothing);
    }
    Ok(sitemap)
}

fn gunzip(bytes: &[u8]) -> Result<String, SitemapError> {
    let mut decompressed = Vec::new();
    // One byte past the limit is enough to know the file is over it.
    GzDecoder::new(bytes)
        .take(MAX_DECOMPRESSED_BYTES + 1)
        .read_to_end(&mut decompressed)
        .map_err(|error| SitemapError::Gzip(error.to_string()))?;
    if decompressed.len() as u64 > MAX_DECOMPRESSED_BYTES {
        return Err(SitemapError::TooLarge);
    }
    Ok(String::from_utf8_lossy(&decompressed).into_owned())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const PAGES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:image="http://www.google.com/schemas/sitemap-image/1.1">
  <url>
    <loc>https://example.org/</loc>
    <lastmod>2026-11-30</lastmod>
    <image:image><image:loc>https://example.org/cover.png</image:loc></image:image>
  </url>
  <url><loc> https://example.org/search?q=tide&amp;page=2 </loc></url>
  <url><loc><![CDATA[https://example.org/a&b]]></loc></url>
  <url><loc>https://example.org/caf&#233;</loc></url>
</urlset>"#;

    #[test]
    fn a_sitemap_lists_its_pages_and_not_their_images() {
        let sitemap = parse(PAGES.as_bytes()).expect("the sitemap parses");
        assert_eq!(
            sitemap.pages,
            [
                "https://example.org/",
                "https://example.org/search?q=tide&page=2",
                "https://example.org/a&b",
                "https://example.org/café",
            ]
        );
        assert!(sitemap.sitemaps.is_empty());
    }

    #[test]
    fn an_index_lists_other_sitemaps() {
        let index = r#"<sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
<sitemap><loc>https://example.org/sitemap-posts.xml</loc></sitemap>
<sitemap><loc>https://example.org/sitemap-pages.xml.gz</loc><lastmod>2026-11-30</lastmod></sitemap>
</sitemapindex>"#;
        let sitemap = parse(index.as_bytes()).expect("the index parses");
        assert!(sitemap.pages.is_empty());
        assert_eq!(
            sitemap.sitemaps,
            [
                "https://example.org/sitemap-posts.xml",
                "https://example.org/sitemap-pages.xml.gz"
            ]
        );
    }

    #[test]
    fn a_compressed_sitemap_is_decompressed() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(PAGES.as_bytes())
            .expect("writing to memory succeeds");
        let compressed = encoder.finish().expect("the stream closes");
        let sitemap = parse(&compressed).expect("the compressed sitemap parses");
        assert_eq!(sitemap.pages.len(), 4);
    }

    #[test]
    fn a_page_that_is_not_a_sitemap_is_refused() {
        let page =
            "<html><head><title>Not found</title></head><body><p>Nothing here.</p></body></html>";
        assert_eq!(parse(page.as_bytes()), Err(SitemapError::Nothing));
        assert!(matches!(
            parse(&[0x1f, 0x8b, 0x00, 0x01]),
            Err(SitemapError::Gzip(_))
        ));
    }
}
