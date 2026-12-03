# Changelog

What changed for the people who use deepcrawl, most recent first. Dates are the day a version reached npm (from the npm registry) unless a line says otherwise. This file was rebuilt from the git history, the npm registry and the GitHub releases.

## 2.0.0-beta.2

A preview, published under the npm tag `next`: `npx -y deepcrawl-mcp@next`. `@latest` stays on 1.2.0. What follows describes 2.0 as it is in this preview.

Since 2.0.0-beta.1 (2026-12-02):

- **`trackChanges` left `deepcrawl_scrape`** for a tool of its own, `deepcrawl_track`: a call that still sends it is refused and told so.
- New: Word, Excel and PowerPoint documents read as text, the `browser` parameter, the commands `scrape`, `track`, `crawl`, `map` and `init` from a terminal.
- The supervisor checks where an update comes from before it uses it, and releases reach npm without an npm token.
- Fixed: a cache entry lost when the same page was stored twice at once, a PDF whose text had no size limit, crawl and clone following a redirect out of what `robots.txt` or the path patterns allow, and a flaw of the SQLite embedded by the engine (RUSTSEC-2026-0459).
- The sources of the embedded engine, Moli, are now in this repository (`third_party/`), not fetched from other repositories at build time.

**The server is rewritten in Rust and ships as a native executable** (macOS on Apple silicon and Intel, Linux x64), installed by npm for your system. Node is still needed to start it; Playwright is no longer used.

- **Three engines instead of two.** A page is read by a plain request, then by Moli, a headless browser engine compiled into the executable, then by the Chrome installed on your machine. A reading no engine could confirm says so.
- **Six new tools**, ten in all: `deepcrawl_batch` (up to 20 pages in one call), `deepcrawl_search` (web and news search without an API key), `deepcrawl_extract` (the data of a page as JSON), `deepcrawl_screenshot`, `deepcrawl_interact` (click, type, scroll and wait on a page before reading it), and `deepcrawl_track` (what changed on a page since it was last read).
- `deepcrawl_scrape` reads PDFs and Word, Excel and PowerPoint documents (.docx, .xlsx, .pptx) as text, keeps or drops parts of a page by CSS selector, and returns HTML on request.
- `deepcrawl_track` keeps its reading of a page as the reference on disk, so it is a tool of its own and is not announced as read-only, where `deepcrawl_scrape` is.
- `deepcrawl_crawl` and `deepcrawl_map` obey `robots.txt` for the links they follow, keep to a part of a site with `includePaths`, `excludePaths` and `maxDepth`, and a crawl resumes from a cache on disk.
- `browser` on the tools that read pages chooses whether a browser may be used: `"auto"` (the default), `"never"` for the plain request alone, faster and without starting a browser, or `"always"`, which is what `jsRender: true` asks.
- Releases are published to npm by the release workflow itself (trusted publishing): the workflow no longer uses an npm token.
- `DEEPCRAWL_PROXY` sends every engine through a proxy of yours, on the public internet only.
- **From a terminal**, without an MCP client: `deepcrawl-mcp scrape`, `track`, `crawl` and `map` print what their tools return, and `deepcrawl-mcp init` declares the server in Claude Code, Claude Desktop, Cursor, Windsurf, Gemini CLI and Codex, keeping a copy of each file as it was before. (Not yet on npm: added after the first build of this beta.)

What changes for the protections of 1.2.0 ([SECURITY.md](SECURITY.md) describes them as they are now):

- **`DEEPCRAWL_ALLOW_PRIVATE` is gone.** No setting lets the server read a local address.
- The local proxy that checks what a rendered page loads now serves the embedded engine as well as Chrome, counts the bytes of each tool call, and refuses any program that does not present the token of the page being read.
- Chrome reads each page in a browser context of its own inside one Chrome kept for the life of the server, instead of a new browser per page.
- A PDF or an office document may weigh 50 MB and a file of a clone 30 MB; a page stays at 10 MiB and a tool call at 100 MiB, with the same two variables.
- A crawl reads 4 pages at a time, without the random delay of 1.x. The scope of a site tolerates `www` and `http`/`https` on the same port.
- The cache of a crawl and the references of `deepcrawl_track` are written to disk, under the cache folder of your system.
- The supervisor installs an update without its install scripts and only uses it once its npm signatures and its provenance are verified, and the provenance names this repository and its release workflow. (Not yet on npm: added after the first build of this beta.)
- No `.mcpb` bundle yet: the MCP Registry stays on 1.x.

## 1.2.0 (2026-12-01)

**Security fixes. They concern every earlier version, up to and including 1.1.1. Update.**

- **Requests to the local network (SSRF).** Earlier versions fetched any URL an agent gave them, followed redirects without a check, and with `jsRender` handed the URL to Chromium as it was, `file://` included. An agent, or a page that had misled one, could read `localhost`, hosts of the private network or a cloud metadata address. Now only `http` and `https` URLs are fetched, and a request is refused when the host resolves to a loopback, private, link-local, carrier-grade NAT or reserved address, at the first URL and at each of 5 redirects at most. A rendered page sends all its traffic through a local proxy that applies the same rules. `DEEPCRAWL_ALLOW_PRIVATE=1` allows local addresses again, for example to read your own development server.
- **Writes of `deepcrawl_clone`.** Earlier versions wrote into any folder named by the agent, created it, followed symbolic links, and overwrote what was there. The output folder must now be an absolute path to a new or empty folder, or to one created by an earlier clone (it holds a `.deepcrawl-clone` marker file). Each file is checked to be inside that folder, and a symbolic link on the way is refused. **This changes behavior:** a clone into a folder that already holds other files is refused, and so is a relative `outputDir`.
- **Response size.** Earlier versions read any response whole into memory. A response is now dropped past 10 MiB after decompression (`DEEPCRAWL_MAX_RESPONSE_BYTES`), and a tool call stops after 100 MiB of downloads (`DEEPCRAWL_MAX_TOTAL_BYTES`).
- **Page cap of a clone.** With `depth` 1 or more, the 100-page cap was checked when links were queued, not when pages were fetched: a page with 300 links led to 301 page requests. The cap now holds at fetch time, and the result says how many queued pages were left out.
- **Origin scope.** `deepcrawl_map` fetched sitemaps named in `robots.txt` on any host and listed sitemap URLs of any host. Crawl, clone and map now stay on the origin the starting URL leads to after its redirects, and a later redirect that leaves it is refused.
- **Page cap of a crawl.** Two pages of one batch that linked to the same address both fetched it, and a batch could go past the limit: a crawl with `maxPages: 100` on a site whose pages link to each other made about 220 requests. An address is now queued once and a batch never goes past the limit.
- **Hostile stylesheets could freeze the server.** `url(...)` references were read with a regular expression that took minutes on a few megabytes of `url(` without a closing bracket. They are read in linear time.
- **WebRTC in a rendered page** sent UDP packets that the proxy does not see, to local addresses too. It is switched off on every route that does not go through the proxy.
- **`deepcrawl_map` ignored `maxUrls` for a sitemap index**: an index of 5,000 entries listed 5,000 addresses.
- The IPv4-translated form of a local address (`::ffff:0:127.0.0.1`) is refused like the others.

Fixes:

- A crawl whose starting URL redirects to another host (from `example.com` to `www.example.com`) returned one page. It now continues on the host it was redirected to.
- `deepcrawl_clone` counted pages and assets that failed as cloned. It counts what was saved and lists failures apart, with the reason.
- `deepcrawl_clone` saves the files that stylesheets and inline styles refer to with `url(...)` (fonts, background images). The code for stylesheets existed and was never called.
- `deepcrawl_clone` saves a page reached through a redirect under the path of its final address.
- `deepcrawl_crawl`: `includeImages` had no effect. It now lists the image URLs of each page.
- `deepcrawl_scrape` returns the metadata it extracts (Open Graph tags, author, keywords, robots, viewport). They were computed and dropped.
- `deepcrawl_map` says when the page it was given could not be read.
- A page that answers with an HTTP error is reported with its status (`HTTP 404 from <url>`) instead of `Failed to fetch <url>`.
- The start-up log said "JS rendering: ON" when the Playwright library was installed without its Chromium. It says ON only when Chromium is there, and otherwise how to install it.
- The Chrome-on-macOS client-hint headers (`Sec-Ch-Ua`) were sent with every user agent, Firefox, Safari and Windows included. They now match the user agent, and are left out for Firefox and Safari.

Changes:

- Tool descriptions, result labels and error messages are in English (`Error: ...` instead of `Erreur: ...`), and describe what each tool does without comparison to other products.
- The server sends the MCP client a short usage note at connection: which tool to use first, the limits the code enforces, and that a clone writes to disk (2026-11-26, revised with the fixes above).
- Documentation: the README states what the tool installs, fetches and writes, how to uninstall it and what it cannot do; `SECURITY.md` and this changelog are new. The comparison table with Firecrawl was replaced by sourced facts.

## 1.1.1

npm: 2026-11-14. Git tag, GitHub release and `.mcpb` bundle: 2026-10-28.

- **Automatic updates.** The MCP client now starts a supervisor (`bin/supervise.cjs`) that runs the server behind it, installs new npm releases in the background in `~/.soflution/mcp/deepcrawl-mcp/`, and switches to them when no request is in flight, without a restart of the client. A version that fails to start is dropped and the previous one keeps running. `SOFLUTION_AUTO_UPDATE=0` or `NO_UPDATE_NOTIFIER=1` turns it off.
- Started directly with `node dist/index.js`, the server does not update itself; it checks npm once and mentions a newer version in its first tool result.
- First version published to npm from GitHub Actions with provenance.
- Install instructions use `deepcrawl-mcp@latest`.

## 1.1.0

npm: 2026-02-19. Git tag, GitHub release and first `.mcpb` bundle: 2026-10-26.

- **JavaScript rendering.** New `jsRender` option on `deepcrawl_scrape`, `deepcrawl_crawl` and `deepcrawl_clone`: the page is rendered in a headless Chromium through Playwright when it is available, with a fallback to a plain fetch. `playwright` became an optional dependency.
- Requests rotate between seven desktop browser user-agent strings, carry browser-like headers, and wait a random 200 to 1,200 ms before each page (100 to 600 ms before each asset).
- 2026-10-26: listed in the official MCP Registry, first as `io.github.Soflutionltd/deepcrawl`, then as `com.soflution/deepcrawl` (the first name is deprecated). The bundle of this tag is the 1.1.0 code with a later lock file; the server code is unchanged.

## 1.0.0

npm: 2026-02-19. No git tag and no GitHub release.

- First version: `deepcrawl_scrape` (one page to markdown), `deepcrawl_crawl` (up to 100 pages of one site), `deepcrawl_map` (URLs from sitemaps and from the links of a page) and `deepcrawl_clone` (a local copy of a page with its assets).
