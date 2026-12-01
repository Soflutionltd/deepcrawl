// The 100-page cap of deepcrawl_clone holds at fetch time: a page with 300 links leads to 100 page
// requests, not 301. The test is slow on purpose: each page request waits 200 to 1,200 ms.
import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";
import { call, connect, startSite, tempDir } from "./helpers.mjs";

test("a clone of a page with 300 links fetches 100 pages at most, and says it stopped", { timeout: 400_000 }, async () => {
  const links = Array.from({ length: 300 }, (_, index) => `<a href="/page-${index}">page ${index}</a>`).join("\n");
  const site = await startSite((request, response) => {
    const body = request.url === "/" ? `<html><body>${links}</body></html>` : `<html><body>${request.url}</body></html>`;
    response.writeHead(200, { "content-type": "text/html" }).end(body);
  });
  const temp = tempDir();
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  try {
    const result = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: join(temp.dir, "out"), depth: 1 });
    assert.equal(result.isError, false, result.text);
    assert.equal(site.hits.length, 100, `${site.hits.length} requests`);
    assert.match(result.text, /100-page limit/);
    assert.match(result.text, /201 queued pages were not fetched/);
  } finally {
    await client.close();
    await site.close();
    temp.remove();
  }
});
