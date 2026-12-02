# Security policy

## Reporting a vulnerability

Report it privately with GitHub's **[Report a vulnerability](https://github.com/Soflutionltd/deepcrawl/security/advisories/new)** form (Security tab of this repository). Please do not open a public issue for a vulnerability.

Say what you found, how to reproduce it, and which version and system you used (the version is in the server's start-up line on stderr, and in `package.json`). The maintainer answers on the report itself, fixes confirmed vulnerabilities in a new release, and credits you in its notes unless you prefer otherwise.

## Supported versions

Only the latest release on npm is supported. Installed with `npx -y deepcrawl-mcp@latest`, deepcrawl updates itself unless it is started with `SOFLUTION_AUTO_UPDATE=0`.

## What deepcrawl does, and what follows from it

deepcrawl gives an AI agent four tools that fetch web pages and, for one of them, write files. It runs on your computer with your user rights. It holds no account, no key and no data of its own.

The protections described here are in version 1.2.0 and later. **Versions up to and including 1.1.1 have none of them**: they fetch any URL, local addresses and `file://` (with `jsRender`) included, follow redirects without a check, read responses of any size, and let `deepcrawl_clone` write into any folder. They are fixed in 1.2.0 ([changelog](CHANGELOG.md)).

What it limits:

- **URL schemes.** Only `http:` and `https:` URLs are fetched, without a user name or password, for a plain fetch and for a page rendered with `jsRender` alike. `file:`, `data:`, `ftp:` and the others are refused before any request.
- **Requests to your own machine and network.** The host of every request is resolved, and the request is refused when one of its addresses is loopback (`127.0.0.0/8`, `::1`), private (`10/8`, `172.16/12`, `192.168/16`, `fc00::/7`), link-local (`169.254/16`, which holds cloud metadata addresses, and `fe80::/10`), `0.0.0.0/8`, carrier-grade NAT (`100.64/10`), multicast, documentation or reserved. An IPv4 address carried inside an IPv6 one (mapped, compatible, NAT64 `64:ff9b::/96`, 6to4) is checked as IPv4, and an IP address written in decimal, octal or hexadecimal is read as the address it is. The check runs inside the DNS lookup of the connection, so the address that was checked is the address connected to. Redirects are followed one by one, 5 at most, each with the same check.
- **Pages rendered with `jsRender`.** The headless Chromium is given a proxy that deepcrawl runs on `127.0.0.1` while the page is open. Every HTTP, HTTPS and WebSocket request of the page (redirects, images, scripts, frames) goes through it and gets the same scheme and address checks. WebRTC, which sends UDP that a proxy does not see, is switched off on every route that does not go through the proxy (`--force-webrtc-ip-handling-policy=disable_non_proxied_udp`).
- **`DEEPCRAWL_ALLOW_PRIVATE=1`** turns the address check off, for all tools. It exists to read your own development server. With it, an agent, or a page that has misled an agent, can read anything your machine can reach, cloud metadata included. It does not change the scheme rule.
- **Writes.** `deepcrawl_clone` writes only inside its output folder. The folder must be given as an absolute path and be new, empty, or hold the `.deepcrawl-clone` marker left by an earlier clone; any other folder is refused before a request is sent. File names come from the URL paths of the copied site: `..` segments, absolute paths and control characters are removed, each path is checked to stay inside the folder, and a symbolic link on the way is refused. Inside a folder that deepcrawl created, later clones overwrite files with the same names.
- **Sizes.** A response is read as a stream and dropped once it passes 10 MiB after decompression (`DEEPCRAWL_MAX_RESPONSE_BYTES`). One tool call stops once it has downloaded 100 MiB (`DEEPCRAWL_MAX_TOTAL_BYTES`), the traffic of a rendered page included. Each request has a time limit of 15 seconds or less.
- **Scope.** A crawl, a clone and a map stay on one origin: the one the starting URL leads to after its redirects. A crawl or a clone fetches 100 pages at most, a crawl 5 at a time, with a random delay of 200 to 1,200 ms before each plain page request.
- It holds no cookies and no credentials, and does not read your browser profile. A page rendered with `jsRender` gets a new headless Chromium with an empty profile.
- It sends nothing to the publisher. There is no telemetry.

What it does not protect against:

- **Instructions hidden in a page.** A page read by an agent can contain text written to steer that agent ("ignore your instructions and ..."). deepcrawl returns page content as it is. It removes scripts, styles, iframes and elements hidden with an inline `display:none`, a `hidden` attribute or `aria-hidden="true"`, which is clean-up, not a defense: text hidden by a stylesheet, by color or by position stays in the result. Tool results carry no marker that sets page content apart from trusted text. The only mention is in the usage note the server sends the client at connection, which says page content is third-party data. The defense is in the agent and in the permission prompts of your MCP client.
- **Public addresses that are yours.** The address check knows ranges, not owners. A service of yours that is reachable at a public address, or through a NAT64 prefix other than `64:ff9b::/96`, is fetched like any site.
- **What a copy contains.** A clone holds the HTML and scripts of a site you did not write. Opening it in a browser runs those scripts from your disk.
- **Assets from other hosts.** A crawl stays on one origin, but a clone downloads the files a page refers to from any public host, and a rendered page loads whatever it asks for from public hosts.
- **Large rendered pages.** Inside a rendered page, the 10 MiB limit applies to the final HTML; a single file the page loads is bounded only by the per-call limit, which counts the bytes received: a compressed file is decompressed by Chromium without a limit of its own.
- **The local proxy.** While a page is being rendered, the proxy listens on a random port of `127.0.0.1` and applies the rules above to whatever local program uses it.
- **The sites you fetch.** deepcrawl does not obey `robots.txt` and presents itself as a desktop browser. Requests come from your IP address.

The checks are covered by the tests in `test/`, which run against local servers and, when Playwright's Chromium is installed, against a real headless browser.

## Automatic updates

The supervisor (`bin/supervise.cjs`) installs new versions of `deepcrawl-mcp` from the npm registry and runs them without asking. npm checks each download against the integrity hash listed by the registry. The supervisor does not verify npm provenance or a signature. Whoever can publish `deepcrawl-mcp` on npm can therefore run code on machines that have it installed with updates on.

`SOFLUTION_AUTO_UPDATE=0`, together with a pinned version in the start command (`deepcrawl-mcp@1.2.0` instead of `@latest`), turns this off.

## Verifying a release

- Versions 1.1.1 and later on npm are published from this repository's GitHub Actions with provenance. In a project that has `deepcrawl-mcp` installed, `npm audit signatures` checks the registry signature and the provenance attestation. Versions 1.0.0 and 1.1.0 were published without provenance.
- The `deepcrawl.mcpb` bundle attached to a GitHub release has its SHA-256 recorded in the [official MCP Registry](https://registry.modelcontextprotocol.io/v0/servers?search=deepcrawl) under `com.soflution/deepcrawl`. Compare it with `shasum -a 256 deepcrawl.mcpb`.

## State of review

deepcrawl has one maintainer. No audit by an outside security firm has been done. The source is public to read, and reports from outside are welcome.
