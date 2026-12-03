# Security policy

## Reporting a vulnerability

Report it privately with GitHub's **[Report a vulnerability](https://github.com/Soflutionltd/deepcrawl/security/advisories/new)** form (Security tab of this repository). Please do not open a public issue for a vulnerability.

Say what you found, how to reproduce it, and which version and system you used (the version is in `package.json`, and in the name the server gives its MCP client). The maintainer answers on the report itself, fixes confirmed vulnerabilities in a new release, and credits you in its notes unless you prefer otherwise.

## Supported versions

Only the latest release on npm is supported. Installed with `npx -y deepcrawl-mcp@latest`, deepcrawl updates itself unless it is started with `SOFLUTION_AUTO_UPDATE=0`.

## What deepcrawl does, and what follows from it

deepcrawl gives an AI agent ten tools that fetch web pages; one of them writes files (`deepcrawl_clone`), one acts on a page (`deepcrawl_interact`) and one keeps on disk the last reading of a page it watches (`deepcrawl_track`). The seven others are announced to the client as read-only. It runs on your computer with your user rights. It holds no account, no key and no data of its own.

This section describes version 2.0.0-beta.1 and later, where the server is a native executable. The 1.x versions were a Node program with four tools: the protections of 1.2.0 are kept, by other means where the engines changed, and the differences are listed in the [changelog](CHANGELOG.md). **Versions up to and including 1.1.1 have none of them.**

What it limits:

- **URL schemes.** Only `http:` and `https:` URLs are fetched, without a user name or password, by every tool and every engine. `file:`, `data:`, `ftp:` and the others are refused before any request.
- **Requests to your own machine and network.** A request is refused when its host is, or resolves to, an address that is loopback (`127.0.0.0/8`, `::1`), private (`10/8`, `172.16/12`, `192.168/16`, `fc00::/7`), link-local (`169.254/16`, which holds cloud metadata addresses, and `fe80::/10`), `0.0.0.0/8`, carrier-grade NAT (`100.64/10`), multicast, documentation, benchmarking or reserved. An IPv4 address carried inside an IPv6 one (mapped, compatible, translated `::ffff:0:a.b.c.d`, NAT64 `64:ff9b::/96`, 6to4 `2002::/16`) is checked as IPv4, and an IP address written in decimal, octal or hexadecimal is read as the address it is. For a plain request the check runs inside the DNS lookup of the connection, so the address that was checked is the address connected to. Redirects are followed one by one, 5 at most, each with the same check.
- **Pages read by a browser engine.** The embedded engine (Moli) and Chrome are given a proxy that deepcrawl opens on `127.0.0.1`. Every HTTP, HTTPS and WebSocket connection of a page (redirects, images, scripts, frames) is opened by that proxy, to an address that passed the check above: here too the address checked is the address connected to. Chrome is started so that its requests to this machine go through the proxy as well, and are refused there. WebRTC, which sends UDP that a proxy does not see, is switched off on every route that does not go through the proxy (`--force-webrtc-ip-handling-policy=disable_non_proxied_udp`). The proxy only serves the page being read: each read presents a random token of its own, and a request without a valid token is refused, so another program on your machine cannot use it. A connection on which the remote side says nothing for 120 seconds is closed.
- **No way to lift the address check.** There is no setting that lets deepcrawl read a local address. (1.2.0 had `DEEPCRAWL_ALLOW_PRIVATE=1`; it is gone.) To read your own development server, use a tool made for it.
- **Writes.** `deepcrawl_clone` writes only inside its output folder. The folder is an absolute path without `..` (by default `~/deepcrawl-clones/<host>`), and must be absent, empty, or hold the `.deepcrawl-clone` marker left by an earlier clone; any other folder is refused before a request is sent to the site. The folder itself may not be a symbolic link. File names come from the URL paths of the copied site: `..` segments, absolute paths and control characters are removed, and nothing is written through a symbolic link below the folder. Inside a folder that deepcrawl marked, later clones overwrite files with the same names. The other tools write only under the cache folder (`DEEPCRAWL_CACHE_DIR`, or the cache folder of your system): pages a crawl read, kept a day, and the reference of a page read with `deepcrawl_track`. A click in `deepcrawl_interact` never downloads a file.
- **Sizes.** A response to a plain request is read as a stream and dropped once it passes 10 MiB after decompression (`DEEPCRAWL_MAX_RESPONSE_BYTES`); a PDF or an office document is allowed 50 MB and a file of a clone 30 MB. One tool call stops once it has downloaded 100 MiB (`DEEPCRAWL_MAX_TOTAL_BYTES`), whatever the engine: the traffic of a page read by Moli or Chrome is counted by the proxy, as the bytes received. The HTML a browser engine hands back is refused past the 10 MiB of a page. A value that is not a number of bytes above zero stops the server at start-up instead of lifting the limit.
- **Time.** A plain request has 15 seconds. A page read by Moli has 30 seconds, by Chrome 40, and a visit with actions 90. A crawl starts no page after 90 seconds, a map after 45, a clone after 150.
- **Scope.** A crawl, a clone and a map stay on one site: the host the starting URL leads to after its redirects, with or without `www`, on the same port, in `http` or `https`. A later page whose redirects leave that site is not kept, and a sitemap or a `robots.txt` on another host, or served from one after a redirect, is not read. A crawl or a clone fetches 100 pages at most, 4 at a time; a map lists 500 addresses at most.
- **`robots.txt`.** A crawl, a clone and a map that follows links leave alone the pages `robots.txt` disallows. The page you ask for by its address is always read, by every tool.
- **Typing.** `deepcrawl_interact` refuses to type into a field that takes a password, a payment card or a one-time code, judged by the type and the name of the field that has the cursor.
- It holds no cookies and no credentials, and does not read your browser profile. Chrome runs in a throwaway profile, and each page is read in a browser context of its own, discarded after the read: no cookie, storage or cache passes from one page to the next.
- It sends nothing to the publisher. There is no telemetry.

What it does not protect against:

- **Instructions hidden in a page.** A page read by an agent can contain text written to steer that agent ("ignore your instructions and ..."). deepcrawl returns page content as it is. Tool results carry no marker that sets page content apart from trusted text. The usage note the server sends the client at connection says page content is third-party data. The defense is in the agent and in the permission prompts of your MCP client. This matters most for `deepcrawl_interact`, which clicks and types where the agent says.
- **Public addresses that are yours.** The address check knows ranges, not owners. A service of yours that is reachable at a public address, or through a NAT64 prefix other than `64:ff9b::/96`, is fetched like any site.
- **A proxy you name.** With `DEEPCRAWL_PROXY`, the proxy resolves host names, not deepcrawl: only addresses written as numbers, and the address a read ended at, are checked on your machine. The proxy itself must be on the public internet, so what it can reach is its network, not yours.
- **What a copy contains.** A clone holds the HTML and scripts of a site you did not write. Opening it in a browser runs those scripts from your disk.
- **Assets from other hosts.** A crawl stays on one site, but a clone downloads the files a page refers to from any public host, and a page read by a browser engine loads whatever it asks for from public hosts.
- **Large rendered pages.** Inside a browser engine, the 10 MiB limit applies to the final HTML, once the engine has built the page. What the page loads is bounded only by the per-call limit, which counts the bytes received: a compressed file is decompressed by Moli or Chrome without a limit of its own.
- **Folders above the clone folder.** A symbolic link among the folders that already exist above the output folder is followed (on macOS `/tmp` is one). Only the output folder and what is below it are checked.
- **Fields built to hide what they are.** The check before typing reads the type and the name of a field: a page that disguises a password field as a plain one passes it.
- **The sites you fetch.** deepcrawl presents itself as a desktop browser and sends requests from your IP address, without a delay between the pages of a crawl. The page you name is read whatever `robots.txt` says.
- **Its dependencies.** The SQLite library embedded by the Moli engine is a version with a known vulnerability (RUSTSEC-2026-0459), reachable only by opening a database file prepared by an attacker. deepcrawl opens no database it did not create. It will be updated when Moli updates it.

The checks are covered by the tests of the repository (`cargo test`), which run against local servers; the tests that start a real Chrome are run on purpose (`cargo test -- --ignored --test-threads=1`), and the release workflow has every platform read real pages before anything is published.

## Automatic updates

The supervisor (`bin/supervise.cjs`) installs new versions of `deepcrawl-mcp` from the npm registry and runs them without asking. Before it uses one, it checks where it comes from (since the version after 2.0.0-beta.1):

- the update is installed with `--ignore-scripts`: nothing of it runs before the checks;
- `npm audit signatures` must find every installed package signed by the registry and every provenance attestation genuine;
- the provenance of `deepcrawl-mcp` and of its platform package must be about the very archive that was installed, and name this repository and its release workflow (`bin/update.json`). A package with a genuine provenance from another repository or another workflow, or with a signature that is not genuine, is refused and never picked again on that machine.

When something is missing or the check cannot be made (a package without provenance, no network, npm older than 9.5.0), the update is not used either, and the check is made again later.

What this does not cover:

- **The first start.** `npx -y deepcrawl-mcp@latest` is npm itself fetching the latest version each time the MCP client starts: that download has npm's integrity check only. Pin a version in the start command to decide yourself when it changes.
- **This repository.** Whoever can run its release workflow publishes with the provenance the supervisor expects.
- **An update installed by an earlier supervisor**, which made no such check, and is started as it was left.

`SOFLUTION_AUTO_UPDATE=0`, together with a pinned version in the start command (`deepcrawl-mcp@1.2.0` instead of `@latest`), turns this off.

Since 2.0 the server is a native executable, one npm package per system (`deepcrawl-mcp-darwin-arm64`, `deepcrawl-mcp-darwin-x64`, `deepcrawl-mcp-linux-x64`), built and published by the same GitHub Actions workflow with provenance. That workflow publishes through npm trusted publishing (OIDC): it uses no npm token.

## Verifying a release

- Versions 1.1.1 and later on npm are published from this repository's GitHub Actions with provenance. In a project that has `deepcrawl-mcp` installed, `npm audit signatures` checks the registry signature and the provenance attestation. Versions 1.0.0 and 1.1.0 were published without provenance.
- The `deepcrawl.mcpb` bundle exists for 1.x only: 2.x is not bundled yet, and the MCP Registry still lists 1.x. The bundle attached to a 1.x GitHub release has its SHA-256 recorded in the [official MCP Registry](https://registry.modelcontextprotocol.io/v0/servers?search=deepcrawl) under `com.soflution/deepcrawl`. Compare it with `shasum -a 256 deepcrawl.mcpb`.

## State of review

deepcrawl has one maintainer. No audit by an outside security firm has been done. The source is public to read, and reports from outside are welcome.
