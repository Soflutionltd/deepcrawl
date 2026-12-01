// The limits of deepcrawl_crawl and deepcrawl_map hold when pages link to each other and when a
// sitemap index is long; reading `url(...)` in hostile CSS takes linear time.
import assert from "node:assert/strict";
import { test } from "node:test";
import { cssUrlReferences } from "../dist/files.js";
import { isBlockedAddress } from "../dist/net.js";
import { call, connect, startSite } from "./helpers.mjs";

test("a crawl never requests more pages than maxPages, and no page twice", { timeout: 120_000 }, async () => {
  // Every page links to the next two: the same address is found by two pages of one batch.
  const site = await startSite((request, response) => {
    const n = Number(request.url.replace("/p/", "")) || 0;
    response.writeHead(200, { "content-type": "text/html" })
      .end(`<html><body><a href="/p/${n + 1}">a</a> <a href="/p/${n + 2}">b</a></body></html>`);
  });
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  try {
    const result = await call(client, "deepcrawl_crawl", { url: `${site.origin}/p/0`, maxPages: 12 });
    assert.equal(result.isError, false, result.text);
    assert.equal(site.hits.length, 12, `${site.hits.length} requests`);
    assert.equal(new Set(site.hits).size, 12, "a page was requested twice");
  } finally {
    await client.close();
    await site.close();
  }
});

test("a map lists maxUrls addresses at most, from a sitemap index too", { timeout: 60_000 }, async () => {
  let origin = "";
  const site = await startSite((request, response) => {
    if (request.url === "/sitemap.xml") {
      const entries = Array.from({ length: 500 }, (_, index) => `<sitemap><loc>${origin}/sitemap-${index}.xml</loc></sitemap>`).join("");
      return response.writeHead(200, { "content-type": "application/xml" }).end(`<?xml version="1.0"?><sitemapindex>${entries}</sitemapindex>`);
    }
    if (request.url === "/") return response.writeHead(200, { "content-type": "text/html" }).end("<html><body>home</body></html>");
    response.writeHead(404).end();
  });
  origin = site.origin;
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  try {
    const result = await call(client, "deepcrawl_map", { url: `${site.origin}/`, maxUrls: 10 });
    assert.equal(result.isError, false, result.text);
    assert.equal((result.text.match(/sitemap-\d+\.xml/g) ?? []).length, 10, result.text.slice(0, 400));
  } finally {
    await client.close();
    await site.close();
  }
});

test("cssUrlReferences reads quoted and bare references and stays fast on unclosed url(", () => {
  assert.deepEqual(
    cssUrlReferences(`a{background:url("img/a.png")} b{src:url( 'f.woff2' ) format("woff2")} c{mask:url(m.svg#x)} d{x:url()} e{y:url(two words)}`),
    ["img/a.png", "f.woff2", "m.svg#x"],
  );
  const started = Date.now();
  assert.deepEqual(cssUrlReferences("url(".repeat(500_000)), []);
  assert.ok(Date.now() - started < 2000, `took ${Date.now() - started} ms`);
});

test("an IPv4-translated loopback address is blocked", () => {
  assert.equal(isBlockedAddress("::ffff:0:127.0.0.1"), true);
  assert.equal(isBlockedAddress("::ffff:0:7f00:1"), true);
});
