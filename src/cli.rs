//! The command line: the tools that read a page or a site, asked for from a terminal.
//!
//! A command runs the same tool an MCP client would call, with the same limits, and
//! prints the text that tool returns.

use std::io::Write;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use crate::init::{self, InitArguments};
use crate::mcp::{Call, CrawlToolRequest, Deepcrawl, MapRequest, ScrapeRequest, TrackRequest};
use crate::{budget, guard, proxy};

#[derive(Debug, Parser)]
#[command(
    name = "deepcrawl-mcp",
    version,
    about = "Reads public web pages as markdown, without an API key.",
    long_about = "Reads public web pages as markdown, without an API key.\n\nStarted without a command, it is an MCP server that talks on its input and output."
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Reads one page, or the PDF at that address, and prints it as markdown
    Scrape(ScrapeArguments),
    /// Reads one page, says what changed since it was last tracked, and keeps this reading as the reference
    Track(TrackArguments),
    /// Follows the links of a site and prints the beginning of each page
    Crawl(CrawlArguments),
    /// Lists the addresses of a site
    Map(MapArguments),
    /// Declares this server in the MCP clients of this machine
    #[command(
        long_about = "Declares this server in the MCP clients of this machine: Claude Code, Claude Desktop, Cursor, Windsurf, Gemini CLI and Codex.\n\nWhat a configuration file already holds is kept, and the file as it was is copied beside it before it is changed. Claude Code is asked through its own command, claude mcp add."
    )]
    Init(InitArguments),
}

#[derive(Debug, Args)]
struct ScrapeArguments {
    /// Address of the page (http or https, public internet)
    url: String,
    /// Keep the whole page instead of its main content
    #[arg(long)]
    whole_page: bool,
    /// Leave out the list of links
    #[arg(long)]
    no_links: bool,
    /// Leave out the list of images
    #[arg(long)]
    no_images: bool,
    /// Start with the engines that run JavaScript
    #[arg(long)]
    js: bool,
    /// Whether a browser may read the page: auto, never or always
    #[arg(long, value_name = "WHEN")]
    browser: Option<String>,
    /// How many characters of the page are printed
    #[arg(long, value_name = "COUNT")]
    max_chars: Option<usize>,
    /// Where in the page to start, to read on after a cut
    #[arg(long, value_name = "COUNT")]
    offset: Option<usize>,
    /// markdown, html (cleaned) or rawHtml (as received)
    #[arg(long, value_name = "FORMAT")]
    format: Option<String>,
    /// Keep only what this CSS selector matches (may be repeated)
    #[arg(long = "include-tag", value_name = "SELECTOR")]
    include_tags: Vec<String>,
    /// Remove what this CSS selector matches (may be repeated)
    #[arg(long = "exclude-tag", value_name = "SELECTOR")]
    exclude_tags: Vec<String>,
}

#[derive(Debug, Args)]
struct TrackArguments {
    /// Address of the page (http or https, public internet)
    url: String,
    /// Compare the whole page instead of its main content
    #[arg(long)]
    whole_page: bool,
    /// Leave out the list of links
    #[arg(long)]
    no_links: bool,
    /// Leave out the list of images
    #[arg(long)]
    no_images: bool,
    /// Start with the engines that run JavaScript
    #[arg(long)]
    js: bool,
    /// Whether a browser may read the page: auto, never or always
    #[arg(long, value_name = "WHEN")]
    browser: Option<String>,
    /// How many characters of the page are printed
    #[arg(long, value_name = "COUNT")]
    max_chars: Option<usize>,
}

#[derive(Debug, Args)]
struct CrawlArguments {
    /// Address the crawl starts from
    url: String,
    /// How many pages are read
    #[arg(long, value_name = "COUNT")]
    max_pages: Option<usize>,
    /// How many characters of each page are printed
    #[arg(long, value_name = "COUNT")]
    max_chars_per_page: Option<usize>,
    /// List the images of each page
    #[arg(long)]
    images: bool,
    /// Start with the engines that run JavaScript
    #[arg(long)]
    js: bool,
    /// Whether a browser may read the page: auto, never or always
    #[arg(long, value_name = "WHEN")]
    browser: Option<String>,
    /// A page read less than this long ago is taken from the cache
    #[arg(long, value_name = "MINUTES")]
    cache_minutes: Option<u64>,
    /// Only follow addresses whose path matches this pattern (may be repeated)
    #[arg(long = "include-path", value_name = "PATTERN")]
    include_paths: Vec<String>,
    /// Leave out addresses whose path matches this pattern (may be repeated)
    #[arg(long = "exclude-path", value_name = "PATTERN")]
    exclude_paths: Vec<String>,
    /// How many links away from the first page the crawl goes
    #[arg(long, value_name = "LINKS")]
    max_depth: Option<usize>,
}

#[derive(Debug, Args)]
struct MapArguments {
    /// Address of the site, or of one of its pages
    url: String,
    /// How many addresses are listed
    #[arg(long, value_name = "COUNT")]
    max_urls: Option<usize>,
    /// Only list addresses whose path matches this pattern (may be repeated)
    #[arg(long = "include-path", value_name = "PATTERN")]
    include_paths: Vec<String>,
    /// Leave out addresses whose path matches this pattern (may be repeated)
    #[arg(long = "exclude-path", value_name = "PATTERN")]
    exclude_paths: Vec<String>,
}

/// `None` for a flag that was not given, so that the tool keeps its own default.
fn given(flag: bool) -> Option<bool> {
    flag.then_some(true)
}

/// `None` for an option that was not given, so that the tool keeps its own default.
fn listed(values: Vec<String>) -> Option<Vec<String>> {
    (!values.is_empty()).then_some(values)
}

impl Command {
    /// The tool to run, or `init`, which is no tool.
    fn into_call(self) -> Result<Call, InitArguments> {
        Ok(match self {
            Self::Init(arguments) => return Err(arguments),
            Self::Scrape(asked) => Call::Scrape(ScrapeRequest {
                url: asked.url,
                main_content_only: asked.whole_page.then_some(false),
                include_links: asked.no_links.then_some(false),
                include_images: asked.no_images.then_some(false),
                js_render: given(asked.js),
                browser: asked.browser,
                max_chars: asked.max_chars,
                offset: asked.offset,
                track_changes: None,
                format: asked.format,
                include_tags: listed(asked.include_tags),
                exclude_tags: listed(asked.exclude_tags),
            }),
            Self::Track(asked) => Call::Track(TrackRequest {
                url: asked.url,
                main_content_only: asked.whole_page.then_some(false),
                include_links: asked.no_links.then_some(false),
                include_images: asked.no_images.then_some(false),
                js_render: given(asked.js),
                browser: asked.browser,
                max_chars: asked.max_chars,
                offset: None,
            }),
            Self::Crawl(asked) => Call::Crawl(CrawlToolRequest {
                url: asked.url,
                max_pages: asked.max_pages,
                max_chars_per_page: asked.max_chars_per_page,
                include_images: given(asked.images),
                js_render: given(asked.js),
                browser: asked.browser,
                cache_minutes: asked.cache_minutes,
                include_paths: listed(asked.include_paths),
                exclude_paths: listed(asked.exclude_paths),
                max_depth: asked.max_depth,
            }),
            Self::Map(asked) => Call::Map(MapRequest {
                url: asked.url,
                max_urls: asked.max_urls,
                include_paths: listed(asked.include_paths),
                exclude_paths: listed(asked.exclude_paths),
            }),
        })
    }
}

/// True when the first argument asks for the command line: a command, or the help or
/// the version. Any other option starts the server, as it did before there were commands:
/// an MCP client may add one of its own.
pub fn is_asked(first: &std::ffi::OsStr) -> bool {
    let first = first.to_string_lossy();
    !first.starts_with('-') || ["-h", "--help", "-V", "--version"].contains(&first.as_ref())
}

/// Runs the command the program was started with. What cannot be understood ends the
/// program here, with the usage.
pub fn run() -> ExitCode {
    let call = match Cli::parse().command.into_call() {
        Ok(call) => call,
        Err(arguments) => return init::run(arguments),
    };
    let answer = match answer(call) {
        Ok(answer) => answer,
        Err(error) => {
            eprintln!("deepcrawl-mcp: {error}");
            return ExitCode::FAILURE;
        }
    };
    match answer {
        Ok(text) => {
            // A reader that stopped listening, `head` for one, is not worth a message.
            let mut output = std::io::stdout().lock();
            match writeln!(output, "{text}").and_then(|()| output.flush()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Err(refusal) => {
            eprintln!("{refusal}");
            ExitCode::FAILURE
        }
    }
}

/// What the tool answered, or as the outer error why it could not be asked at all.
fn answer(call: Call) -> Result<Result<String, String>, Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // The same refusals as the server: a proxy or a limit that cannot be read stops here.
        let proxy = proxy::Proxy::from_environment(guard::AddressPolicy::PublicOnly).await?;
        let limits = budget::Limits::from_environment()?;
        let tools = Deepcrawl::new(proxy, limits)?;
        let answer = tools.answer(call).await;
        // The Chrome a page may have needed must not outlive the command.
        tools.shutdown().await;
        Ok(answer)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Call {
        Cli::try_parse_from(std::iter::once(&"deepcrawl-mcp").chain(arguments))
            .expect("the arguments are understood")
            .command
            .into_call()
            .expect("a tool was asked for")
    }

    #[test]
    fn what_is_not_asked_is_left_to_the_tool() {
        let Call::Scrape(request) = parsed(&["scrape", "https://example.com"]) else {
            panic!("scrape was asked");
        };
        assert_eq!(request.url, "https://example.com");
        assert_eq!(request.main_content_only, None);
        assert_eq!(request.include_links, None);
        assert_eq!(request.include_images, None);
        assert_eq!(request.js_render, None);
        assert_eq!(request.max_chars, None);
        assert_eq!(request.format, None);
        assert_eq!(request.include_tags, None);
        assert_eq!(request.track_changes, None);
    }

    #[test]
    fn the_options_of_a_scrape_reach_the_tool() {
        let Call::Scrape(request) = parsed(&[
            "scrape",
            "https://example.com",
            "--whole-page",
            "--no-links",
            "--no-images",
            "--js",
            "--max-chars",
            "500",
            "--offset",
            "20",
            "--format",
            "html",
            "--include-tag",
            "article",
            "--include-tag",
            "main",
            "--exclude-tag",
            "nav",
        ]) else {
            panic!("scrape was asked");
        };
        assert_eq!(request.main_content_only, Some(false));
        assert_eq!(request.include_links, Some(false));
        assert_eq!(request.include_images, Some(false));
        assert_eq!(request.js_render, Some(true));
        assert_eq!(request.browser, None);
        assert_eq!(request.max_chars, Some(500));
        assert_eq!(request.offset, Some(20));
        assert_eq!(request.format.as_deref(), Some("html"));
        assert_eq!(
            request.include_tags,
            Some(vec!["article".to_owned(), "main".to_owned()])
        );
        assert_eq!(request.exclude_tags, Some(vec!["nav".to_owned()]));
    }

    #[test]
    fn tracking_is_a_command_of_its_own() {
        let Call::Track(request) = parsed(&[
            "track",
            "https://example.com/pricing",
            "--whole-page",
            "--max-chars",
            "500",
            "--browser",
            "never",
        ]) else {
            panic!("track was asked");
        };
        assert_eq!(request.browser.as_deref(), Some("never"));
        assert_eq!(request.url, "https://example.com/pricing");
        assert_eq!(request.main_content_only, Some(false));
        assert_eq!(request.max_chars, Some(500));
        assert_eq!(request.include_links, None);
        assert_eq!(request.js_render, None);
        // The option scrape had is gone: a reading that keeps a reference is asked by name.
        let scrape_tracking = Cli::try_parse_from([
            "deepcrawl-mcp",
            "scrape",
            "https://example.com",
            "--track-changes",
        ]);
        assert!(scrape_tracking.is_err());
    }

    #[test]
    fn the_options_of_a_crawl_and_of_a_map_reach_their_tools() {
        let Call::Crawl(crawl) = parsed(&[
            "crawl",
            "https://example.com/docs",
            "--max-pages",
            "5",
            "--max-depth",
            "2",
            "--include-path",
            "/docs/*",
            "--images",
        ]) else {
            panic!("crawl was asked");
        };
        assert_eq!(crawl.max_pages, Some(5));
        assert_eq!(crawl.max_depth, Some(2));
        assert_eq!(crawl.include_paths, Some(vec!["/docs/*".to_owned()]));
        assert_eq!(crawl.include_images, Some(true));
        assert_eq!(crawl.js_render, None);

        let Call::Map(map) = parsed(&[
            "map",
            "https://example.com",
            "--max-urls",
            "50",
            "--exclude-path",
            "/blog/*",
        ]) else {
            panic!("map was asked");
        };
        assert_eq!(map.max_urls, Some(50));
        assert_eq!(map.exclude_paths, Some(vec!["/blog/*".to_owned()]));
        assert_eq!(map.include_paths, None);
    }

    #[test]
    fn an_option_that_is_not_ours_still_starts_the_server() {
        use std::ffi::OsStr;

        for asked in ["scrape", "track", "init", "download", "--help", "-V"] {
            assert!(is_asked(OsStr::new(asked)), "{asked}");
        }
        for left_to_the_server in ["--stdio", "-x", "--transport=stdio"] {
            assert!(
                !is_asked(OsStr::new(left_to_the_server)),
                "{left_to_the_server}"
            );
        }
    }

    #[test]
    fn a_command_that_does_not_exist_or_lacks_its_address_is_refused() {
        let run = |arguments: &[&str]| {
            Cli::try_parse_from(std::iter::once(&"deepcrawl-mcp").chain(arguments))
        };
        assert!(run(&["download", "https://example.com"]).is_err());
        assert!(run(&["scrape"]).is_err());
        assert!(run(&["scrape", "https://example.com", "--max-chars", "many"]).is_err());
    }
}
