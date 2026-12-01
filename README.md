<p align="center">
  <img src="static/banner.svg" alt="deepcrawl" width="700" />
</p>

<p align="center">
  <strong>A local MCP server that lets an AI agent read public web pages as markdown, list a site's URLs, crawl up to 100 pages, and save a local copy of a page.</strong>
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/deepcrawl-mcp"><img src="https://img.shields.io/npm/v/deepcrawl-mcp.svg?style=flat-square&color=06b6d4" alt="npm version" /></a>
  <img src="https://img.shields.io/badge/tools-4-8b5cf6?style=flat-square" alt="4 tools" />
  <img src="https://img.shields.io/badge/license-MIT-06b6d4?style=flat-square" alt="MIT license" />
  <img src="https://img.shields.io/badge/API_keys-none-06b6d4?style=flat-square" alt="no API keys" />
</p>

<p align="center">
  <a href="cursor://anysphere.cursor-deeplink/mcp/install?name=deepcrawl-mcp&config=eyJ0eXBlIjoic3RkaW8iLCJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsImRlZXBjcmF3bC1tY3BAbGF0ZXN0Il19"><img src="https://img.shields.io/badge/Install_in-Cursor-blue?style=for-the-badge&logo=data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCI+PHBhdGggZD0iTTEyIDJMMiAxMmwxMCAxMCAxMC0xMEwxMiAyeiIgZmlsbD0id2hpdGUiLz48L3N2Zz4=" alt="Install in Cursor" /></a>
</p>

---

deepcrawl is a small Node.js program (package `deepcrawl-mcp` on npm) that an MCP client such as Claude or Cursor starts on your computer. It gives the agent four tools: `deepcrawl_scrape`, `deepcrawl_crawl`, `deepcrawl_map` and `deepcrawl_clone`. It needs no account and no API key, and every request leaves from your own machine.

It is not related to the `deepcrawl` package on npm, which is a different project by another author.

## Is it for you?

- **Yes, if your agent needs to read public pages**: an article, a documentation site, a changelog. It returns markdown, it can list the URLs of a site, and it can crawl up to 100 pages of one site in a call.
- **Yes, if you want a local copy of a simple static page** to study its HTML and CSS. See [Known limits](#known-limits) for what a copy contains and what it leaves out.
- **Probably not, if you need** pages behind a login, sites protected against robots (CAPTCHA, browser checks), large crawls, proxies, structured data extraction, PDF parsing, or a crawler that obeys `robots.txt`. deepcrawl does none of these. A hosted service or a larger crawler fits better ([How it compares](#how-it-compares)).
- **It runs on your computer**, wherever Node.js 18.17 or later runs. It talks to the MCP client over stdio only, so claude.ai in a web browser and the mobile apps cannot use it.

## Before you install

- **License.** MIT ([LICENSE](LICENSE)).
- **What gets installed.** The npm package (about 106 kB unpacked for 1.1.1, per the npm registry) and its dependencies: `@modelcontextprotocol/sdk`, `cheerio`, `turndown`, and the optional `playwright` library. No browser is downloaded unless you ask for one ([JavaScript rendering](#javascript-rendering)).
- **What runs.** Two Node.js processes while your MCP client is open: a supervisor (`bin/supervise.cjs`) and the server behind it. Nothing runs when the client is closed.
- **It updates itself.** The supervisor installs new npm releases in the background and switches to them without asking. The new code runs with your user rights. `SOFLUTION_AUTO_UPDATE=0` turns this off ([Automatic updates](#automatic-updates)).
- **What an agent can do with it.** Fetch any URL you could reach from your machine, and write files to any folder you can write to.
  - There is no block list. `localhost`, addresses on your home or office network, and cloud metadata addresses are fetched like any other URL, and redirects are followed. The content comes back to the agent.
  - `deepcrawl_clone` writes into the folder the agent names (default `~/deepcrawl-clones/<domain>`). Files that already exist with the same names are overwritten without a prompt.
  - Your MCP client's permission prompt, if it has one, is the only confirmation step.
- **It presents itself as a web browser.** Each request carries one of seven desktop browser user-agent strings, picked at random, plus browser-like headers. It does not identify itself as a bot.
- **It does not read `robots.txt` rules.** `deepcrawl_map` reads `robots.txt` only to find `Sitemap:` lines. `Disallow`, `Crawl-delay` and `noindex` are not looked at.
- **Responsible use is on you.** Pages you fetch stay under their owners' copyright and terms of use, and may contain personal data. A local copy of a site is a copy of someone else's work. Requests come from your IP address, so a site that objects will block or contact you, not the publisher of this tool.
- **One maintainer, and no audit by an outside party.** The source is about 1,250 lines in `src/` and `bin/` and can be read in one sitting ([Security](SECURITY.md)).

## Install

**Cursor.** Click the "Install in Cursor" button above, or add the entry below to `~/.cursor/mcp.json`.

**Claude Code.**

```bash
claude mcp add deepcrawl-mcp -- npx -y deepcrawl-mcp@latest
```

**Any MCP client, by hand.** Add this to the client's MCP settings file:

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

**Claude desktop app.** Each [GitHub release](https://github.com/Soflutionltd/deepcrawl/releases/latest) carries a `deepcrawl.mcpb` extension bundle, the same file the [official MCP Registry](https://registry.modelcontextprotocol.io/v0/servers?search=deepcrawl) lists as `com.soflution/deepcrawl` with its SHA-256. Open it from **Settings > Extensions**. The bundle does not contain Playwright.

**From a terminal**, to check that it starts (it then waits for an MCP client on stdin; Ctrl+C stops it):

```bash
npx -y deepcrawl-mcp@latest
```

To stay on one version, write `deepcrawl-mcp@1.1.1` instead of `@latest` and set `SOFLUTION_AUTO_UPDATE=0` in the entry's `env`.

### Automatic updates

Installed as above, deepcrawl keeps itself up to date without a restart of Claude or Cursor. The MCP client talks to the supervisor (`bin/supervise.cjs`), which stays connected while the server runs behind it.

1. Ten seconds after it starts, then every 6 hours, the supervisor asks `registry.npmjs.org` for the latest version of `deepcrawl-mcp`.
2. When there is a newer one, it runs `npm install` for that version into `~/.soflution/mcp/deepcrawl-mcp/<version>/`. This downloads the package and its dependencies from the npm registry. npm checks each download against the integrity hash the registry lists.
3. As soon as no request is in flight, the supervisor starts the new version, replays the MCP handshake to it, switches over, and tells the client the tool list may have changed.
4. A version that does not answer within 30 seconds, stops within 30 seconds of starting, or fails to stay up three times in a row is dropped. The previous version keeps running, and the dropped one is not picked again on that machine (`~/.soflution/mcp/deepcrawl-mcp/state.json`).

What this does and does not guarantee:

- Version 1.1.1 was published from GitHub Actions with npm provenance. The supervisor does not check provenance or any signature itself. It trusts the npm registry and whoever can publish `deepcrawl-mcp` there.
- The version check is one HTTP GET for the package name. It carries no identifier and nothing about your machine or your use.
- The update needs `npm` on your `PATH` (or next to `node`). Without it, the supervisor logs that a version is available and installs nothing.

Turn it off with `SOFLUTION_AUTO_UPDATE=0` or `NO_UPDATE_NOTIFIER=1`; it is also off when `CI` is set. Note that `npx -y deepcrawl-mcp@latest` itself fetches the latest release each time the client starts it, whatever these variables say. Pin a version in the command to avoid that.

Started directly with `node dist/index.js` (for example from a git clone), deepcrawl does not update itself. It makes one version check three seconds after start and mentions a newer version once, in its first tool result.

### JavaScript rendering

By default deepcrawl fetches the HTML the server sends and does not run JavaScript. Pages built in the browser (many React, Next.js or SvelteKit sites) can come back empty.

`jsRender: true` on `deepcrawl_scrape`, `deepcrawl_crawl` or `deepcrawl_clone` renders the page in a headless Chromium driven by [Playwright](https://playwright.dev). `deepcrawl_map` has no such option.

- The `playwright` library is an optional dependency, installed with deepcrawl by npm (about 19 MB unpacked for `playwright` and `playwright-core` 1.65.1, per the npm registry). It does not include a browser.
- Download Playwright's Chromium once:

  ```bash
  npx playwright install chromium
  ```

  This is a separate, large download kept in Playwright's own cache folder ([Uninstall](#uninstall)). It is Playwright's Chromium build, not your everyday browser.
- Each rendered page gets a new headless browser with an empty profile: no cookies, no saved logins, no extensions. The browser is closed after the page.
- If Chromium is missing, does not match the installed Playwright version, or the page does not settle within 15 seconds, deepcrawl falls back to a plain fetch without an error message.

## Tools

Version 1.1.1 writes its tool descriptions, result labels and error messages in French (`Erreur: ...`). Page content is returned in its original language.

### `deepcrawl_scrape`

Fetches one page and returns its title, meta description, final URL and content as markdown, followed by the image URLs and the first 50 links found.

With `mainContentOnly` (the default), the content is the first `<main>`, `<article>`, `[role="main"]` or common content container on the page (`.content`, `.post-content`, `.entry-content`, `#content`, `#main`); when none is found, the whole page is converted. Scripts, styles, iframes, SVG, hidden elements and 1-pixel images are removed in both cases.

```
"Scrape https://example.com and give me the main content"
```

| Parameter | Default | Description |
|-----------|---------|-------------|
| `url` | required | Page URL to scrape |
| `mainContentOnly` | `true` | Return only the main content container when one is found |
| `includeLinks` | `true` | List the links found (first 50 shown) |
| `includeImages` | `true` | List image URLs |
| `jsRender` | `false` | Render with Playwright's Chromium when it is installed |

### `deepcrawl_crawl`

Starts from one URL and follows links that stay on the same origin (same scheme, host and port). Returns each page's title, URL and markdown. **Each page's markdown is cut to its first 2,000 characters in the result**; use `deepcrawl_scrape` to read a page in full.

It fetches up to 5 pages at a time and stops at `maxPages`. Links to common non-HTML files (`.pdf`, images, `.css`, `.js`, `.zip`, audio, video) are skipped. Pages that fail are listed at the end.

```
"Crawl https://docs.example.com and return its pages as markdown"
```

| Parameter | Default | Description |
|-----------|---------|-------------|
| `url` | required | Starting URL |
| `maxPages` | `20` | Maximum pages to fetch (capped at 100) |
| `includeImages` | `false` | Accepted, but image URLs are not part of the crawl result in 1.1.1 |
| `jsRender` | `false` | Render with Playwright's Chromium when it is installed |

### `deepcrawl_map`

Lists URLs of a site without converting its pages. It looks at `/sitemap.xml`, `/sitemap_index.xml` and `/sitemap-index.xml` (it stops at the first one that yields URLs), at the sitemaps named in `robots.txt`, and at the same-origin links on the page you give it.

```
"Map the pages of https://example.com"
```

| Parameter | Default | Description |
|-----------|---------|-------------|
| `url` | required | Site URL |
| `maxUrls` | `200` | Maximum URLs to list |

### `deepcrawl_clone`

Saves a page to a local folder: its HTML, and the stylesheets, scripts, images, icons, preloaded files and social preview image the HTML refers to. The references to downloaded files are rewritten to local paths. With `depth` 1 or more, it also follows same-origin links and saves those pages.

```
"Save a local copy of https://example.com in ~/deepcrawl-clones"
```

| Parameter | Default | Description |
|-----------|---------|-------------|
| `url` | required | Page URL to copy |
| `outputDir` | `~/deepcrawl-clones/<domain>` | Output folder (dots in the domain become underscores) |
| `depth` | `0` | Link depth: 0 = this page only, 1+ = follow same-origin links |
| `jsRender` | `false` | Render with Playwright's Chromium when it is installed |

A copy is most faithful for a single static page at the root of a site. [Known limits](#known-limits) lists what is not copied.

### Request behavior, for all tools

| | |
|---|---|
| Delay before each page request | random, 200 to 1,200 ms (none before a Playwright render) |
| Delay before each asset download (clone) | random, 100 to 600 ms |
| Concurrency | 5 pages at a time for a crawl; one request at a time for the other tools |
| Timeout | 15 s per request (10 s for a sitemap, 5 s for `robots.txt`) |
| Retries | none |
| Redirects | followed |
| Cookies, logins, forms | none sent, none filled |
| User agent | one of seven desktop browser strings (Chrome, Safari, Firefox, Edge), chosen at random per request |
| `robots.txt` rules | not read |

On `main`, not yet published to npm: the server also sends the MCP client a short usage note at connection. See the [changelog](CHANGELOG.md).

## Your data

- **What it reads.** The URLs the agent passes to it, and the pages and files those URLs lead to. It does not read your files, your browser profile, your cookies or your history.
- **What it writes.**
  - `deepcrawl_clone` writes the copied files under `~/deepcrawl-clones/<domain>/`, or under the folder the agent names.
  - The supervisor writes under `~/.soflution/mcp/deepcrawl-mcp/`: `state.json` (the installed version and the versions it dropped), a lock file during an install, and one folder per installed version.
  - `deepcrawl_scrape`, `deepcrawl_crawl` and `deepcrawl_map` write nothing to disk. There is no cache, no history and no log file. Start-up and update messages go to stderr, which your MCP client may keep in its own logs.
- **What goes on the network.**
  - Requests to the sites the agent asks for, from your IP address, with the browser-like headers described above. A clone also downloads assets from other hosts when the page refers to them (a CDN, a font service).
  - The version check to `registry.npmjs.org` and, when there is a new version, its download from the npm registry.
  - Nothing is sent to Soflution. There is no telemetry and no account.
- **Where the content goes next.** Tool results go to your MCP client and from there to the language model it uses. deepcrawl has no say over that part.

## Uninstall

1. Remove the `deepcrawl-mcp` entry from your MCP client:

   ```bash
   claude mcp remove deepcrawl-mcp     # Claude Code
   ```

   In Cursor, delete the `deepcrawl-mcp` entry from `~/.cursor/mcp.json`. In the Claude desktop app, remove the extension in **Settings > Extensions**. In any other client, delete the entry from its MCP settings file.

2. Delete what it left on disk:

   ```bash
   rm -rf ~/.soflution/mcp/deepcrawl-mcp   # versions installed by the updater, and its state
   rm -rf ~/deepcrawl-clones               # the copies made by deepcrawl_clone, in the default folder
   ```

   Copies written to another folder stay where the agent put them.

3. Optional, shared with other tools:

   ```bash
   rm -rf ~/.npm/_npx                         # npx's cache: every package npx has run, not only this one
   rm -rf ~/Library/Caches/ms-playwright      # macOS: Playwright's browsers, if you installed Chromium
   rm -rf ~/.cache/ms-playwright              # Linux: same
   ```

   On Windows the same folders are `%USERPROFILE%\.soflution\mcp\deepcrawl-mcp`, `%USERPROFILE%\deepcrawl-clones` and `%LOCALAPPDATA%\ms-playwright`. Other projects that use Playwright on the same machine share the browser cache.

deepcrawl installs no service, no login item and no hook, and changes no settings file other than the MCP entry you added.

## Known limits

**Sites it cannot read**

- Pages behind a login, a paywall or a cookie wall. It sends no cookies and fills no forms.
- Sites protected against robots. Rotating the user agent and adding delays gets past simple filters only; a CAPTCHA or a browser check stops it, with or without `jsRender`. The user-agent strings date from early 2024 (Chrome 121 and 122, Firefox 123, Safari 17.3), and the Chrome client-hint headers are sent whichever user agent was picked.
- A page that answers with an HTTP error is reported as `Failed to fetch <url>`, without the status code.
- PDF and other non-HTML documents are not converted.

**Crawl and map**

- 100 pages at most per crawl, and 2,000 characters of markdown per page in the result.
- The crawl stays on the origin of the URL you give. If that URL redirects to another host (for example from `example.com` to `www.example.com`), only the first page is returned. Give the final address.
- URLs that differ only by their query string or `#fragment` count as different pages.
- `deepcrawl_map` does not open the sitemaps listed in a sitemap index (it lists the sitemap files themselves), does not read compressed sitemaps (`.xml.gz`), and takes only the links of the one page you give it. On a site without a sitemap, expect a partial list. URLs found in a sitemap are not filtered by host.

**Clone**

- Not copied: files referenced from inside a stylesheet (most web fonts and CSS background images), inline-style backgrounds, `srcset` and `<picture>` sources, video and audio, and anything the page loads with JavaScript at run time.
- Local paths are written relative to the output folder. A page that is not at the root of the site is saved in a subfolder (`/pricing` becomes `pricing/index.html`), and its rewritten references then point to the wrong place.
- Links between pages are not rewritten; they still point to the live site or to absolute paths.
- Files are named after the URL path only. Two URLs with the same path and different query strings, or the same path on two hosts, overwrite each other.
- With `depth` 1 or more, the 100-page cap is applied when links are queued, not when pages are fetched, so a page with many links can lead to more than 100 pages being fetched.
- The page and asset counts in the result include the ones that failed to download.

**Other**

- No size limit on a response: a very large page is read whole into memory.
- `jsRender` starts one browser per page, and up to five at once during a crawl.
- At start-up the log reads "JS rendering: ON" as soon as the Playwright library is found, even when no Chromium is installed.
- Nothing here was measured or reviewed by a third party.

## How it compares

deepcrawl is the small end of this category: one process on your machine, no account, four tools, 100 pages per crawl. It was not benchmarked against the tools below, and no speed or quality claim is made.

- **[Firecrawl](https://www.firecrawl.dev)** is a hosted API with a free plan (1,000 credits a month) and paid plans from $19 a month (Hobby, billed monthly). Its source is published under AGPL-3.0 and can be self-hosted. Sources: [firecrawl.dev/pricing](https://www.firecrawl.dev/pricing) and [github.com/firecrawl/firecrawl](https://github.com/firecrawl/firecrawl), read on 2026-12-01.
- **[Crawl4AI](https://github.com/unclecode/crawl4ai)** is an open source crawler (Apache-2.0) that you run yourself. Source: its repository, read on 2026-12-01.
- **[Apify](https://apify.com)** is a hosted platform for running scrapers.

What deepcrawl has that a hosted API does not: nothing to sign up for, and requests that leave from your own machine. What it lacks: everything listed under [Known limits](#known-limits), starting with protected sites, scale, and `robots.txt` handling.

## Also by Soflution

- **[brandcheck](https://github.com/Soflutionltd/BrandCheck)** - Brand name availability checks
- **[depsonar](https://github.com/Soflutionltd/depsonar)** - Dependency audit, security scan, license check

## Changelog and security

- [CHANGELOG.md](CHANGELOG.md): what changed in each version.
- [SECURITY.md](SECURITY.md): how to report a vulnerability, and what the tool does and does not protect.

## License

MIT. See [LICENSE](LICENSE).
