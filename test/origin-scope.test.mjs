// Scope: crawl, clone and map stay on one origin, the one of the starting URL after its redirects.
// Two local sites on different ports stand for two hosts.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { call, connect, startSite, tempDir } from "./helpers.mjs";

const xml = (body) => ({ headers: { "content-type": "application/xml" }, body });
let other;
let main;
let client;
let temp;

before(async () => {
  // `other` is the host typed by the user: its home redirects to `main`, where the site really is.
  other = await startSite((request, response) => {
    if (request.url === "/") return response.writeHead(302, { location: `${main.origin}/home` }).end();
    if (request.url === "/sitemap.xml" || request.url === "/robots.txt") return response.writeHead(404).end();
    response.writeHead(200, { "content-type": "text/html" }).end("<html><title>Other host</title><body>other host content</body></html>");
  });
  main = await startSite((request, response) => {
    const html = (body) => response.writeHead(200, { "content-type": "text/html" }).end(`<html><head><title>${request.url}</title></head><body><main>${body}</main></body></html>`);
    switch (request.url) {
      case "/home":
        return html(`<a href="/p1">1</a><a href="/p2">2</a><a href="/home">self</a><a href="/leaves">leaves</a><a href="${other.origin}/elsewhere">elsewhere</a>`);
      case "/p1":
      case "/p2":
        return html(`page ${request.url}`);
      case "/leaves":
        return response.writeHead(302, { location: `${other.origin}/secret` }).end();
      case "/robots.txt":
        return response.writeHead(200, { "content-type": "text/plain" }).end(`User-agent: *\nSitemap: ${other.origin}/foreign-sitemap.xml\nSitemap: ${main.origin}/extra-sitemap.xml\n`);
      case "/sitemap.xml":
        return response.writeHead(200, xml("").headers).end(`<urlset><url><loc>${main.origin}/from-sitemap</loc></url><url><loc>${other.origin}/foreign</loc></url><url><loc>http://169.254.169.254/latest</loc></url><url><loc>not a url</loc></url></urlset>`);
      case "/extra-sitemap.xml":
        return response.writeHead(200, xml("").headers).end(`<urlset><url><loc>${main.origin}/from-extra</loc></url><url><loc>${other.origin}/foreign-2</loc></url></urlset>`);
      default:
        return response.writeHead(404).end();
    }
  });
  client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  temp = tempDir();
});

after(async () => {
  await client.close();
  await other.close();
  await main.close();
  temp.remove();
});

test("a crawl whose starting URL redirects to another host continues on that host, and only there", async () => {
  other.hits.length = 0;
  main.hits.length = 0;
  const result = await call(client, "deepcrawl_crawl", { url: `${other.origin}/`, maxPages: 10 });
  assert.match(result.text, /^# Crawl finished: 3 pages/);
  for (const path of ["/home", "/p1", "/p2"]) assert.match(result.text, new RegExp(`\\*\\*URL:\\*\\* ${main.origin}${path}\\n`));
  assert.equal(main.hits.filter((path) => path === "/home").length, 1, "the page reached by redirect is read once");
  assert.match(result.text, /## Errors\n- .*\/leaves: Refused: .*\/secret is outside /);
  assert.deepEqual(other.hits, ["/"], "the other host only got the starting request");
  assert.doesNotMatch(result.text, /other host content/);
});

test("a clone follows the same rule", async () => {
  other.hits.length = 0;
  const out = join(temp.dir, "clone");
  const result = await call(client, "deepcrawl_clone", { url: `${other.origin}/`, outputDir: out, depth: 1 });
  assert.equal(result.isError, false, result.text);
  assert.match(result.text, /\*\*Pages saved:\*\* 3\n/);
  for (const file of ["home/index.html", "p1/index.html", "p2/index.html"]) assert.ok(existsSync(join(out, file)), file);
  assert.match(result.text, /## Pages not saved\n- .*\/leaves: Refused: .*\/secret is outside /);
  assert.equal(existsSync(join(out, "elsewhere/index.html")), false);
  assert.deepEqual(other.hits, ["/"]);
});

test("a map keeps only the sitemaps and URLs of the final origin", async () => {
  for (const start of [`${main.origin}/home`, `${other.origin}/`]) {
    other.hits.length = 0;
    const result = await call(client, "deepcrawl_map", { url: start });
    assert.equal(result.isError, false, result.text);
    const listed = result.text.split("\n").filter((line) => line.startsWith("- ")).map((line) => line.slice(2));
    assert.deepEqual(listed.sort(), ["/from-extra", "/from-sitemap", "/home", "/leaves", "/p1", "/p2"].map((path) => `${main.origin}${path}`).sort(), start);
    assert.match(result.text, /\*\*From sitemaps:\*\* 2\n/);
    assert.match(result.text, /\*\*From page links:\*\* 4\n/);
    assert.equal(other.hits.includes("/foreign-sitemap.xml"), false, "a sitemap on another host is not fetched");
    assert.deepEqual(other.hits, start.startsWith(other.origin) ? ["/"] : []);
  }
});

test("a map says when the page given could not be read", async () => {
  const result = await call(client, "deepcrawl_map", { url: `${main.origin}/gone` });
  assert.match(result.text, /## Page not read\n- .*\/gone: HTTP 404/);
  assert.match(result.text, /\/from-sitemap/);
});
