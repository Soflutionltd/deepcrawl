//! robots.txt: the pages a site asks crawlers to leave alone, and where its sitemaps are.

use texting_robots::Robot;
use url::Url;

/// The name deepcrawl answers to in a robots.txt; a site that does not name it gets its `*` rules.
const AGENT: &str = "deepcrawl";

pub struct Robots {
    /// `None` when the site has no usable robots.txt: everything may be read.
    rules: Option<Robot>,
}

impl Robots {
    /// For a site without a robots.txt.
    pub fn allow_all() -> Self {
        Self { rules: None }
    }

    /// A file that cannot be parsed sets no rule, as for any crawler: it is not a robots.txt.
    pub fn parse(text: &[u8]) -> Self {
        Self {
            rules: Robot::new(AGENT, text).ok(),
        }
    }

    pub fn allows(&self, url: &Url) -> bool {
        match &self.rules {
            Some(rules) => rules.allowed(url.as_str()),
            None => true,
        }
    }

    /// The sitemap addresses the file declares.
    pub fn sitemaps(&self) -> &[String] {
        match &self.rules {
            Some(rules) => &rules.sitemaps,
            None => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(path: &str) -> Url {
        Url::parse(&format!("https://example.org{path}")).expect("test address parses")
    }

    const RULES: &[u8] = b"# comment\nUser-agent: *\nDisallow: /admin/\nDisallow: /search\nDisallow: /*?sort=\nAllow: /admin/help\n\nSitemap: https://example.org/sitemap.xml\nsitemap: https://example.org/news.xml\n";

    #[test]
    fn disallowed_paths_are_left_alone() {
        let robots = Robots::parse(RULES);
        assert!(robots.allows(&address("/")));
        assert!(robots.allows(&address("/guides/tides")));
        assert!(robots.allows(&address("/admin/help")));
        assert!(!robots.allows(&address("/admin/users")));
        assert!(!robots.allows(&address("/search?q=tide")));
        assert!(!robots.allows(&address("/guides/?sort=date")));
    }

    #[test]
    fn declared_sitemaps_are_listed() {
        assert_eq!(
            Robots::parse(RULES).sitemaps(),
            [
                "https://example.org/sitemap.xml",
                "https://example.org/news.xml"
            ]
        );
    }

    #[test]
    fn rules_written_for_deepcrawl_win_over_the_general_ones() {
        let robots =
            Robots::parse(b"User-agent: deepcrawl\nDisallow: /\n\nUser-agent: *\nDisallow:\n");
        assert!(!robots.allows(&address("/guides/tides")));
        let others = Robots::parse(b"User-agent: otherbot\nDisallow: /\n");
        assert!(others.allows(&address("/guides/tides")));
    }

    #[test]
    fn a_site_without_rules_may_be_read() {
        assert!(Robots::allow_all().allows(&address("/admin/users")));
        assert!(Robots::allow_all().sitemaps().is_empty());
        assert!(Robots::parse(b"").allows(&address("/admin/users")));
        assert!(
            Robots::parse(b"<html><body>Not found</body></html>").allows(&address("/admin/users"))
        );
    }
}
