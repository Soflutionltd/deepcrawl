<p align="center">
  <img src="static/banner.svg" alt="deepcrawl" width="700" />
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/deepcrawl-mcp"><img src="https://img.shields.io/npm/v/deepcrawl-mcp.svg?style=flat-square&color=06b6d4" alt="npm version" /></a>
  <img src="https://img.shields.io/badge/tools-10-8b5cf6?style=flat-square" alt="10 tools" />
  <img src="https://img.shields.io/badge/price-free-06b6d4?style=flat-square" alt="free" />
  <img src="https://img.shields.io/badge/API_keys-none-06b6d4?style=flat-square" alt="no API keys" />
  <a href="https://glama.ai/mcp/servers/Soflutionltd/deepcrawl"><img src="https://glama.ai/mcp/servers/Soflutionltd/deepcrawl/badges/score.svg" alt="Soflutionltd/deepcrawl MCP server on Glama"/></a>
</p>

<p align="center">
  <a href="cursor://anysphere.cursor-deeplink/mcp/install?name=deepcrawl-mcp&config=eyJ0eXBlIjoic3RkaW8iLCJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsImRlZXBjcmF3bC1tY3BAbGF0ZXN0Il19"><img src="https://img.shields.io/badge/Install_in-Cursor-blue?style=for-the-badge&logo=data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCI+PHBhdGggZD0iTTEyIDJMMiAxMmwxMCAxMCAxMC0xMEwxMiAyeiIgZmlsbD0id2hpdGUiLz48L3N2Zz4=" alt="Install in Cursor" /></a>
  <a href="https://soflutionltd.github.io/BrandCheck/install.html?name=deepcrawl-mcp&pkg=deepcrawl-mcp"><img src="https://img.shields.io/badge/Install_via-Web-green?style=for-the-badge" alt="Install via Web" /></a>
</p>

---

**Read the public web from your agent: scrape, crawl, search, extract, screenshot, interact and clone.** Runs on your machine. No API key, no account, no subscription.

deepcrawl is one native executable. It reads a page with the cheapest engine that gets its content: a plain request, then [Moli](https://github.com/lexmount/moli), a headless browser engine compiled in, then the Chrome installed on your machine for the pages that refuse everything else.

## Quick start

**Cursor (one click):** the "Install in Cursor" button above.

**Every client of your machine, in one command:**
```bash
npx -y deepcrawl-mcp@latest init
```
It declares deepcrawl in Claude Code, Claude Desktop, Cursor, Windsurf, Gemini CLI and Codex, those it finds. What a configuration file already holds is kept, in its order and re-indented with two spaces, and the file as it was before deepcrawl first changed it is copied beside it (`.before-deepcrawl`). A file that could not be written back as it is (comments, a key given twice, a number too large) is left alone, with the reason; Claude Code is asked through its own `claude mcp add`. `--dry-run` says what would change and changes nothing; `--client cursor` keeps to one client.

**By hand, in any MCP client:**
```json
{
  "mcpServers": {
    "deepcrawl-mcp": {
      "command": "npx",
      "args": ["-y", "deepcrawl-mcp@latest"]
    }
  }
}
```

Node 18.17 or later is needed to start it; the server itself is the executable npm installs for your system (macOS on Apple silicon and Intel, Linux x64). Chrome is optional: without it, the pages only Chrome can read, screenshots and `deepcrawl_interact` are not available, and the rest works.

## Tools

| Tool | What it does |
|------|--------------|
| `deepcrawl_scrape` | One page as clean markdown, with its title, description, images and links. Reads PDFs and Word, Excel and PowerPoint documents (.docx, .xlsx, .pptx) as text. `includeTags` and `excludeTags` keep or drop parts of the page by CSS selector; `format` returns its HTML instead, cleaned (`html`) or as received (`rawHtml`). |
| `deepcrawl_track` | One page as `deepcrawl_scrape` returns it, preceded by what changed since this tool last read it: the lines that appeared and those that disappeared. Keeps the reading as the new reference in the cache folder, which is why it is not announced as read-only. |
| `deepcrawl_batch` | Up to 20 pages in one call, four at a time, in the order asked. |
| `deepcrawl_search` | A web or news search: up to 10 results with title, address and excerpt, limited to a period if asked, and the first pages read in the same call. |
| `deepcrawl_map` | The addresses of a site, from its sitemaps and robots.txt, or by following its links when it has no sitemap. |
| `deepcrawl_crawl` | Follows the links of a site and returns the start of each page. Respects robots.txt. `includePaths`, `excludePaths` and `maxDepth` keep it to the part you need. |
| `deepcrawl_extract` | The data of a page as JSON: metadata, schema.org JSON-LD, and the fields you point at with CSS selectors. |
| `deepcrawl_screenshot` | The page as Chrome displays it: the window or the whole page, PNG or JPEG, at the width you ask for. |
| `deepcrawl_interact` | Clicks, types, scrolls and waits on a page in Chrome, then returns what the page has become. |
| `deepcrawl_clone` | Copies a page, or several, to a folder with their CSS, scripts, images and fonts, addresses rewritten to the local files. |

Every tool describes its parameters to the agent; the server also sends instructions at connection on which tool to use when.

The tools that read pages take `browser`: `"auto"` (the default) moves on to an engine that runs JavaScript when the plain request is not enough, `"never"` keeps to the plain request, faster and without starting a browser, and `"always"` skips the plain request, as `jsRender: true` does.

## From a terminal

The same executable reads a page or a site without an MCP client, and prints what the tool would return:

```bash
npx -y deepcrawl-mcp@latest scrape https://example.com
npx -y deepcrawl-mcp@latest track https://example.com/pricing
npx -y deepcrawl-mcp@latest crawl https://example.com/docs --max-pages 10 --include-path "/docs/*"
npx -y deepcrawl-mcp@latest map https://example.com --max-urls 100
```

`scrape`, `track`, `crawl` and `map` take the options of their tools (`--help` lists them; `--browser never` keeps to the plain request, without starting a browser), apply the same limits and read the same environment variables. A refusal is written to the error output and ends the command with status 1.

## What it will not do

- **Reach your machine or your network.** Only `http` and `https` addresses on the public internet are read. A local or private address, a host name that resolves to one, and every redirect to one are refused. The browser engines send everything a page loads by itself through a local proxy of deepcrawl that applies the same rule. [SECURITY.md](SECURITY.md) says what this covers and what it does not.
- **Fill your memory or your disk.** A page is read up to 10 MiB and one tool call downloads 100 MiB at most. `deepcrawl_clone` only writes into a folder that is new, empty or left by an earlier clone.
- **Log in.** It keeps no cookies between calls and types into no password, card or one-time-code field.
- **Solve CAPTCHAs.** A site that puts one in front of its pages is reported as not read.
- **Pretend.** A page no engine could confirm comes back with a warning; a search or a read that was refused is an error, never an empty result.

## Options

Environment variables, set where the server is configured:

| Variable | Effect |
|----------|--------|
| `DEEPCRAWL_PROXY` | `http://user:password@host:port`: every engine goes through this proxy. Only a proxy on the public internet is accepted. |
| `DEEPCRAWL_CHROME` | Path of the Chrome executable to use instead of the installed one. |
| `DEEPCRAWL_CACHE_DIR` | Where crawled pages (kept a day) and tracked pages are stored. Defaults to the cache folder of your system. |
| `DEEPCRAWL_MAX_RESPONSE_BYTES` | The largest page read, in bytes once decompressed. Defaults to 10485760 (10 MiB). |
| `DEEPCRAWL_MAX_TOTAL_BYTES` | How much one tool call may download, in bytes. Defaults to 104857600 (100 MiB). |

## Automatic updates

The MCP client talks to a small supervisor (`bin/supervise.cjs`) that stays connected while the server runs behind it. At start-up and every 6 hours it asks npm for the latest `deepcrawl-mcp`, installs it in the background in `~/.soflution/mcp/deepcrawl-mcp/`, and switches over as soon as no request is in flight. A version that fails to start is rolled back at once and never picked again on that machine. An update is installed without running its install scripts and is only used once npm has verified its signatures and its provenance, and that provenance names this repository and its release workflow: [SECURITY.md](SECURITY.md) says what this covers.

The supervisor only talks to the npm registry: the version check, then, when there is an update, npm's own download and one request per package for its provenance. Nothing about your machine or your use is sent. Turn it off with `NO_UPDATE_NOTIFIER=1` (or `SOFLUTION_AUTO_UPDATE=0`).

## Next to a hosted service

A hosted scraping service such as Firecrawl runs the browsers and the proxies for you, at volume, and bills by the page. deepcrawl runs on the machine of the agent: it costs nothing and sends your requests to no third party, and it reads from your own address, one machine at a time. Sites that block that address need a proxy of your own (`DEEPCRAWL_PROXY`).

## Build from source

```bash
cargo build --release
cargo test
```

The bench reads a set of public sites through the real executable, from plain pages to pages behind anti-bot layers. It needs the network and is run on purpose: see `tests/sites.rs`.

## Also by Soflution

- **[brandcheck](https://github.com/Soflutionltd/BrandCheck)** - Check brand name availability across 27 platforms
- **[depsonar](https://github.com/Soflutionltd/depsonar)** - Dependency audit, security scan, license check

## Changelog and security

- [CHANGELOG.md](CHANGELOG.md): what changed in each version.
- [SECURITY.md](SECURITY.md): how to report a vulnerability, and what the tool does and does not protect.

## License

MIT. The executable includes the [Moli](https://github.com/lexmount/moli) browser engine (MIT or Apache-2.0): see `NOTICE`.
