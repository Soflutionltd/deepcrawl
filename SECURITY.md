# Security policy

## Reporting a vulnerability

Report it privately with GitHub's **[Report a vulnerability](https://github.com/Soflutionltd/deepcrawl/security/advisories/new)** form (Security tab of this repository). Please do not open a public issue for a vulnerability.

Say what you found, how to reproduce it, and which version and system you used (the version is in the server's start-up line on stderr, and in `package.json`). The maintainer answers on the report itself, fixes confirmed vulnerabilities in a new release, and credits you in its notes unless you prefer otherwise.

## Supported versions

Only the latest release on npm is supported. Installed with `npx -y deepcrawl-mcp@latest`, deepcrawl updates itself unless it is started with `SOFLUTION_AUTO_UPDATE=0`.

## What deepcrawl does, and what follows from it

deepcrawl gives an AI agent four tools that fetch web pages and, for one of them, write files. It runs on your computer with your user rights. It holds no account, no key and no data of its own.

What it does not protect against:

- **Instructions hidden in a page.** A page read by an agent can contain text written to steer that agent ("ignore your instructions and ..."). deepcrawl returns page content as it is. It removes scripts, styles, iframes and elements hidden with an inline `display:none`, a `hidden` attribute or `aria-hidden="true"`, which is clean-up, not a defense: text hidden by a stylesheet, by color or by position stays in the result. Tool results carry no marker that sets page content apart from trusted text. The only mention is in the usage note the server sends the client at connection, which says page content is third-party data; that note is on `main` and not yet in the npm release. The defense is in the agent and in the permission prompts of your MCP client.
- **Requests to your own network.** There is no block list and the host is not checked. An agent, or a page that has misled an agent, can ask for `http://localhost:...`, an address on your local network, or a cloud metadata address, and the answer comes back to the agent. Redirects are followed, so a public URL can lead there too.
- **URL schemes.** The URL is not checked before use. With `jsRender` and Chromium installed, it is handed to Chromium as given. Chromium can open `file://` URLs, so treat `jsRender` as able to return a local file the agent names. This comes from reading the code and was not tested.
- **Writes outside a sandbox.** `deepcrawl_clone` writes to the folder the agent names, creates it when missing, and overwrites files that have the same names. File names come from the URL paths of the site being copied. Pointed at your home folder, a hostile site could choose the subfolder and the name of files written under it. Keep clones in a folder made for them.
- **Unbounded responses.** A response is read whole into memory, with a 15 second timeout and no size limit.
- **The sites you fetch.** deepcrawl does not obey `robots.txt` and presents itself as a desktop browser. Requests come from your IP address.

What it does limit:

- A crawl stays on the origin of the starting URL, fetches 100 pages at most, 5 at a time, with a random delay of 200 to 1,200 ms before each plain request.
- It sends no cookies and no credentials, and does not read your browser profile. A page rendered with `jsRender` gets a new headless Chromium with an empty profile.
- It sends nothing to the publisher. There is no telemetry.

## Automatic updates

The supervisor (`bin/supervise.cjs`) installs new versions of `deepcrawl-mcp` from the npm registry and runs them without asking. npm checks each download against the integrity hash listed by the registry. The supervisor does not verify npm provenance or a signature. Whoever can publish `deepcrawl-mcp` on npm can therefore run code on machines that have it installed with updates on.

`SOFLUTION_AUTO_UPDATE=0`, together with a pinned version in the start command (`deepcrawl-mcp@1.1.1` instead of `@latest`), turns this off.

## Verifying a release

- Version 1.1.1 on npm was published from this repository's GitHub Actions with provenance. In a project that has `deepcrawl-mcp` installed, `npm audit signatures` checks the registry signature and the provenance attestation. Versions 1.0.0 and 1.1.0 were published without provenance.
- The `deepcrawl.mcpb` bundle attached to a GitHub release has its SHA-256 recorded in the [official MCP Registry](https://registry.modelcontextprotocol.io/v0/servers?search=deepcrawl) under `com.soflution/deepcrawl`. Compare it with `shasum -a 256 deepcrawl.mcpb`.

## State of review

deepcrawl has one maintainer. No audit by an outside security firm has been done. The source is public to read, and reports from outside are welcome.
