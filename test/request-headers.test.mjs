// The headers of a request describe one browser: client hints (Sec-Ch-Ua*) are sent only with a
// Chromium user agent, and name the same browser, version and system as that user agent.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { test } from "node:test";
import { call, connect, startSite } from "./helpers.mjs";

function assertCoherent(headers, where) {
  const userAgent = headers["user-agent"];
  assert.ok(userAgent, where);
  const chromium = /Chrome\/(\d+)/.exec(userAgent);
  const hints = Object.keys(headers).filter((name) => name.startsWith("sec-ch-ua"));
  if (!chromium) {
    assert.deepEqual(hints, [], `${where}: ${userAgent} is not Chromium and must not send client hints`);
    return;
  }
  const brands = headers["sec-ch-ua"];
  assert.ok(brands, `${where}: ${userAgent} sends no Sec-Ch-Ua`);
  assert.match(brands, new RegExp(`"Chromium";v="${chromium[1]}"`), `${where}: ${userAgent}`);
  assert.match(brands, userAgent.includes("Edg/") ? /"Microsoft Edge"/ : /"Google Chrome"/, `${where}: ${userAgent}`);
  const platform = userAgent.includes("Windows") ? '"Windows"' : userAgent.includes("Macintosh") ? '"macOS"' : '"Linux"';
  assert.equal(headers["sec-ch-ua-platform"], platform, `${where}: ${userAgent}`);
  assert.equal(headers["sec-ch-ua-mobile"], "?0", where);
}

test("each request's client hints match its user agent", async () => {
  const seen = [];
  const links = Array.from({ length: 39 }, (_, index) => `<a href="/p${index}">p</a>`).join("");
  const site = await startSite((request, response) => {
    seen.push(request.headers);
    response.writeHead(200, { "content-type": "text/html" }).end(`<html><body><main>${request.url === "/" ? links : "leaf"}</main></body></html>`);
  });
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  try {
    await call(client, "deepcrawl_crawl", { url: `${site.origin}/`, maxPages: 40 });
    assert.equal(seen.length, 40);
    seen.forEach((headers, index) => assertCoherent(headers, `request ${index}`));
    const families = new Set(seen.map((headers) => (/Chrome\//.test(headers["user-agent"]) ? "chromium" : "other")));
    assert.deepEqual([...families].sort(), ["chromium", "other"], "40 requests cover both kinds of user agent");
  } finally {
    await client.close();
    await site.close();
  }
});

test("a rendered page sends a Chromium user agent with matching client hints", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");

  const seen = [];
  const site = await startSite((request, response) => {
    seen.push(request.headers);
    response.writeHead(200, { "content-type": "text/html" }).end("<html><body><main id='m'></main><script>document.getElementById('m').textContent='rendered'</script></body></html>");
  });
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  try {
    for (let round = 0; round < 3; round++) {
      const result = await call(client, "deepcrawl_scrape", { url: `${site.origin}/`, jsRender: true });
      assert.match(result.text, /rendered/);
    }
    assert.ok(seen.length >= 3);
    seen.forEach((headers, index) => {
      assert.match(headers["user-agent"], /Chrome\/\d+/, `request ${index}`);
      assertCoherent(headers, `request ${index}`);
    });
  } finally {
    await client.close();
    await site.close();
  }
});
