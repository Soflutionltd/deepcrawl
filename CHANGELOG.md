# Changelog

What changed for the people who use deepcrawl, most recent first. Dates are the day a version reached npm (from the npm registry) unless a line says otherwise. This file was rebuilt from the git history, the npm registry and the GitHub releases.

## Unreleased

On `main`, not yet on npm.

- The server sends the MCP client a short usage note at connection: which tool to use first, the limits it applies, and that a clone writes to disk (2026-11-26).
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
