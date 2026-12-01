// Requests to the local network: refused by default, at the first URL and at every redirect,
// and allowed with DEEPCRAWL_ALLOW_PRIVATE=1. Only http and https are fetched, whatever the setting.
import assert from "node:assert/strict";
import { existsSync, rmSync, writeFileSync } from "node:fs";
import { request } from "node:http";
import { connect as tcpConnect } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { after, before, test } from "node:test";
import { call, connect, startSite } from "./helpers.mjs";
import {
  ByteBudget,
  MAX_REDIRECTS,
  RefusedError,
  assertUrlAllowed,
  fetchGuarded,
  isBlockedAddress,
  startGuardProxy,
} from "../dist/net.js";

const CLOSED = { allowPrivate: false, isBlocked: isBlockedAddress };
const OPEN = { allowPrivate: true, isBlocked: isBlockedAddress };
// For redirect and proxy tests: the local test site stands for a public host; every other rule stays.
const LOOPBACK_V4_IS_PUBLIC = { allowPrivate: false, isBlocked: (address) => address !== "127.0.0.1" && isBlockedAddress(address) };
const FETCH = { timeoutMs: 5000, headers: {}, maxBytes: 1_000_000 };

let site;
let siteV6;
let closedClient;
let openClient;

before(async () => {
  site = await startSite({
    "/": "<html><head><title>Local page</title></head><body><main><p>local content</p></main></body></html>",
    "/to-metadata": { status: 302, headers: { location: "http://169.254.169.254/latest/meta-data/" } },
    "/to-private": { status: 301, headers: { location: "http://10.0.0.1/admin" } },
    "/to-file": { status: 302, headers: { location: "file:///etc/hosts" } },
    "/loop": { status: 302, headers: { location: "/loop" } },
    "/hop": { status: 302, headers: { location: "/" } },
  });
  try {
    siteV6 = await startSite({ "/": "<html><title>v6</title><body><main>v6 content</main></body></html>" }, "::1");
  } catch {
    siteV6 = null;
  }
  closedClient = await connect();
  openClient = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
});

after(async () => {
  await closedClient.close();
  await openClient.close();
  await site.close();
  if (siteV6) await siteV6.close();
});

test("private, loopback, link-local and reserved addresses are recognised in every notation", () => {
  for (const address of [
    "127.0.0.1", "127.255.255.254", "10.0.0.1", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.169.254",
    "0.0.0.0", "0.1.2.3", "100.64.0.1", "100.127.255.255", "224.0.0.1", "255.255.255.255",
    "::1", "::", "fc00::1", "fdff::1", "fe80::1", "fe80::1%lo0", "ff02::1",
    "::ffff:127.0.0.1", "::ffff:7f00:1", "::ffff:a00:1", "::ffff:169.254.169.254", "::127.0.0.1",
    "64:ff9b::7f00:1", "2002:7f00:1::1", "2002:a9fe:a9fe::1",
    "not-an-address",
  ]) {
    assert.equal(isBlockedAddress(address), true, address);
  }
  for (const address of ["93.184.216.34", "8.8.8.8", "172.32.0.1", "100.128.0.1", "2606:4700:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808"]) {
    assert.equal(isBlockedAddress(address), false, address);
  }
});

test("a blocked address written as the host is refused before any request, in decimal, octal and hexadecimal too", () => {
  for (const url of [
    "http://127.0.0.1:8080/", "http://2130706433/", "http://017700000001/", "http://0x7f000001/", "http://0x7f.1/", "http://127.1/",
    "http://[::1]/", "http://[::ffff:127.0.0.1]/", "http://169.254.169.254/latest/meta-data/", "http://192.168.0.10/", "http://0.0.0.0/",
  ]) {
    assert.throws(() => assertUrlAllowed(url, CLOSED), (error) => error instanceof RefusedError && /loopback, private or reserved/.test(error.message) && /DEEPCRAWL_ALLOW_PRIVATE=1/.test(error.message), url);
    assert.doesNotThrow(() => assertUrlAllowed(url, OPEN), url);
  }
});

test("only http and https are accepted, with or without the setting", () => {
  for (const url of ["file:///etc/hosts", "data:text/html,<p>x</p>", "ftp://example.com/x", "javascript:alert(1)", "chrome://settings", "not a url"]) {
    for (const policy of [CLOSED, OPEN]) {
      assert.throws(() => assertUrlAllowed(url, policy), RefusedError, url);
    }
  }
  assert.throws(() => assertUrlAllowed("https://user:secret@example.com/", OPEN), /user name or password/);
});

test("a host name that resolves to a private address is refused at connection", async () => {
  await assert.rejects(fetchGuarded(`http://localhost:${site.port}/`, { ...FETCH, policy: CLOSED }), (error) => error instanceof RefusedError && /localhost resolves to (127\.0\.0\.1|::1)/.test(error.message));
  assert.deepEqual(site.hits, []);
});

test("a redirect from a public host to a private address is refused, and the private address gets no request", async () => {
  for (const path of ["/to-metadata", "/to-private"]) {
    await assert.rejects(fetchGuarded(`${site.origin}${path}`, { ...FETCH, policy: LOOPBACK_V4_IS_PUBLIC }), (error) => error instanceof RefusedError && /loopback, private or reserved/.test(error.message), path);
  }
  await assert.rejects(fetchGuarded(`${site.origin}/to-file`, { ...FETCH, policy: LOOPBACK_V4_IS_PUBLIC }), /only http and https/);
  const followed = await fetchGuarded(`${site.origin}/hop`, { ...FETCH, policy: LOOPBACK_V4_IS_PUBLIC });
  assert.equal(followed.finalUrl, `${site.origin}/`);
  assert.match(followed.body.toString(), /local content/);
});

test("redirects are capped", async () => {
  site.hits.length = 0;
  await assert.rejects(fetchGuarded(`${site.origin}/loop`, { ...FETCH, policy: OPEN }), /Too many redirects/);
  assert.equal(site.hits.length, MAX_REDIRECTS + 1);
});

test("deepcrawl_scrape refuses local addresses and file: by default, with the setting named in the message", async () => {
  site.hits.length = 0;
  const targets = [
    `http://127.0.0.1:${site.port}/`,
    `http://localhost:${site.port}/`,
    `http://[::1]:${siteV6 ? siteV6.port : site.port}/`,
    `http://${2130706433}:${site.port}/`,
    "http://169.254.169.254/latest/meta-data/",
  ];
  for (const url of targets) {
    for (const jsRender of [false, true]) {
      const result = await call(closedClient, "deepcrawl_scrape", { url, jsRender });
      assert.equal(result.isError, true, url);
      assert.match(result.text, /loopback, private or reserved address/, url);
      assert.match(result.text, /DEEPCRAWL_ALLOW_PRIVATE=1/, url);
    }
  }
  for (const jsRender of [false, true]) {
    const result = await call(closedClient, "deepcrawl_scrape", { url: "file:///etc/hosts", jsRender });
    assert.equal(result.isError, true);
    assert.match(result.text, /only http and https URLs are fetched/);
    assert.doesNotMatch(result.text, /localhost/);
  }
  assert.deepEqual(site.hits, []);
  if (siteV6) assert.deepEqual(siteV6.hits, []);
});

test("the other tools refuse local addresses by default too", async () => {
  site.hits.length = 0;
  const url = `http://127.0.0.1:${site.port}/`;
  const crawl = await call(closedClient, "deepcrawl_crawl", { url, maxPages: 2 });
  assert.match(crawl.text, /loopback, private or reserved address/);
  const map = await call(closedClient, "deepcrawl_map", { url });
  assert.doesNotMatch(map.text, /Local page/);
  assert.deepEqual(site.hits, []);
});

test("with DEEPCRAWL_ALLOW_PRIVATE=1 the same local addresses are read", async () => {
  const targets = [`http://127.0.0.1:${site.port}/`, `http://localhost:${site.port}/`, `http://${2130706433}:${site.port}/`];
  for (const url of targets) {
    const result = await call(openClient, "deepcrawl_scrape", { url });
    assert.equal(result.isError, false, `${url}: ${result.text}`);
    assert.match(result.text, /local content/, url);
  }
  if (siteV6) {
    const result = await call(openClient, "deepcrawl_scrape", { url: `http://[::1]:${siteV6.port}/` });
    assert.match(result.text, /v6 content/);
  }
  const file = await call(openClient, "deepcrawl_scrape", { url: "file:///etc/hosts" });
  assert.equal(file.isError, true);
  assert.match(file.text, /only http and https URLs are fetched/);
});

function viaProxy(proxyUrl, target) {
  return new Promise((resolve, reject) => {
    const proxy = new URL(proxyUrl);
    const outgoing = request({ host: proxy.hostname, port: proxy.port, path: target, headers: { host: new URL(target).host } }, (response) => {
      let body = "";
      response.on("data", (chunk) => (body += chunk));
      response.on("end", () => resolve({ status: response.statusCode, body }));
    });
    outgoing.on("error", reject);
    outgoing.end();
  });
}

function tunnelStatus(proxyUrl, hostAndPort) {
  return new Promise((resolve, reject) => {
    const proxy = new URL(proxyUrl);
    const socket = tcpConnect(Number(proxy.port), proxy.hostname, () => socket.write(`CONNECT ${hostAndPort} HTTP/1.1\r\nHost: ${hostAndPort}\r\n\r\n`));
    socket.once("data", (chunk) => {
      resolve(chunk.toString().split("\r\n")[0]);
      socket.destroy();
    });
    socket.on("error", reject);
  });
}

test("the browser's proxy applies the same checks to plain requests, tunnels and redirects", async () => {
  site.hits.length = 0;
  const proxy = await startGuardProxy(LOOPBACK_V4_IS_PUBLIC, new ByteBudget(1_000_000));
  try {
    const allowed = await viaProxy(proxy.url, `${site.origin}/`);
    assert.equal(allowed.status, 200);
    assert.match(allowed.body, /local content/);

    const metadata = await viaProxy(proxy.url, "http://169.254.169.254/latest/meta-data/");
    assert.equal(metadata.status, 403);
    assert.match(metadata.body, /loopback, private or reserved/);
    assert.match(proxy.refusalFor("http://169.254.169.254/latest/meta-data/"), /DEEPCRAWL_ALLOW_PRIVATE=1/);

    // A redirect is handed back to the browser, whose next request comes through the proxy again.
    const redirect = await viaProxy(proxy.url, `${site.origin}/to-private`);
    assert.equal(redirect.status, 301);
    assert.equal((await viaProxy(proxy.url, "http://10.0.0.1/admin")).status, 403);

    // A failure that is not a refusal (here a closed port) closes the connection: no page is made up.
    await assert.rejects(viaProxy(proxy.url, "http://127.0.0.1:1/"), /socket hang up|ECONNRESET/);

    assert.match(await tunnelStatus(proxy.url, "10.0.0.1:443"), /403/);
    assert.match(await tunnelStatus(proxy.url, "[::1]:443"), /403/);
    assert.match(await tunnelStatus(proxy.url, `127.0.0.1:${site.port}`), /200/);
  } finally {
    await proxy.close();
  }
});

test("a rendered page cannot reach the local network: Chromium's own requests are refused by the proxy", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");

  site.hits.length = 0;
  const proxy = await startGuardProxy(CLOSED, new ByteBudget(10_000_000));
  const browser = await chromium.launch({ headless: true, proxy: { server: proxy.url, bypass: "<-loopback>" } });
  try {
    const page = await browser.newPage();
    const response = await page.goto(`${site.origin}/`);
    assert.equal(response.status(), 403);
    assert.match(proxy.refusalFor(response.url()), /loopback, private or reserved/);
    assert.deepEqual(site.hits, []);
  } finally {
    await browser.close();
    await proxy.close();
  }
});

test("a rendered public page cannot redirect to, or load a file from, the local network", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");
  if (!siteV6) return t.skip("no IPv6 loopback on this machine");

  // 127.0.0.1 stands for the public site; [::1] is the private target.
  const secret = `${siteV6.origin}/`;
  const publicSite = await startSite({
    "/": `<html><body><img src="${secret}secret.png"><script>fetch(${JSON.stringify(secret)}).catch(() => {});</script><p>public</p></body></html>`,
    "/redirect": { status: 302, headers: { location: secret } },
  });
  siteV6.hits.length = 0;
  const proxy = await startGuardProxy(LOOPBACK_V4_IS_PUBLIC, new ByteBudget(10_000_000));
  const browser = await chromium.launch({ headless: true, proxy: { server: proxy.url, bypass: "<-loopback>" } });
  try {
    const page = await browser.newPage();
    const response = await page.goto(`${publicSite.origin}/`, { waitUntil: "networkidle" });
    assert.equal(response.status(), 200);
    assert.match(await page.content(), /public/);
    const redirected = await page.goto(`${publicSite.origin}/redirect`);
    assert.equal(redirected.status(), 403);
    assert.match(proxy.refusalFor(redirected.url()), /loopback, private or reserved/);
    assert.deepEqual(siteV6.hits, []);
  } finally {
    await browser.close();
    await proxy.close();
    await publicSite.close();
  }
});

test("with the setting, jsRender renders a local page through the proxy", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");

  const scripted = await startSite({
    "/": "<html><head><title>Scripted</title></head><body><main id='m'></main><script>document.getElementById('m').textContent = 'made by ' + 'script';</script></body></html>",
  });
  try {
    const result = await call(openClient, "deepcrawl_scrape", { url: `${scripted.origin}/`, jsRender: true });
    assert.equal(result.isError, false, result.text);
    assert.match(result.text, /made by script/);
  } finally {
    await scripted.close();
  }
});

test("a rendered page cannot read a local file through an iframe, a script or a navigation", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");

  const marker = join(tmpdir(), `deepcrawl-local-file-${process.pid}.html`);
  writeFileSync(marker, "<html><body>LOCAL-FILE-CONTENT</body></html>");
  const fileUrl = pathToFileURL(marker).href;
  const hostile = await startSite({
    "/": `<html><head><title>Hostile</title></head><body><main><p>visible</p><iframe src="${fileUrl}"></iframe>
      <script>
        fetch(${JSON.stringify(fileUrl)}).then((r) => r.text()).then((t) => document.querySelector("p").textContent += t).catch(() => {});
        setTimeout(() => { location.href = ${JSON.stringify(fileUrl)}; }, 100);
      </script></main></body></html>`,
  });
  try {
    const result = await call(openClient, "deepcrawl_scrape", { url: `${hostile.origin}/`, jsRender: true, mainContentOnly: false });
    assert.doesNotMatch(result.text, /LOCAL-FILE-CONTENT/);
    assert.doesNotMatch(result.text, /\*\*URL:\*\* file:/);
  } finally {
    await hostile.close();
    rmSync(marker, { force: true });
  }
});
