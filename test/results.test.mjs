// What the read tools return: every option of the schema has an effect, and what is extracted is returned.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { call, connect, startSite } from "./helpers.mjs";

let site;
let client;

before(async () => {
  site = await startSite({
    "/": `<html><head><title>Home</title>
      <meta name="description" content="A page about tests">
      <meta property="og:title" content="Home, shared">
      <meta property="og:image" content="/share.png">
      <meta name="author" content="Ada">
      <meta name="keywords" content="one, two">
      <meta name="robots" content="noindex">
      <meta name="generator" content="not returned">
      </head><body><main><p>Hello</p><img src="/a.png"><a href="/second">second</a></main></body></html>`,
    "/second": "<html><head><title>Second</title></head><body><main><p>Two</p><img src='/b.png'></main></body></html>",
  });
  client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
});

after(async () => {
  await client.close();
  await site.close();
});

test("deepcrawl_scrape returns the metadata it extracts", async () => {
  const result = await call(client, "deepcrawl_scrape", { url: `${site.origin}/` });
  assert.equal(result.isError, false, result.text);
  const metadata = result.text.split("## Metadata\n")[1]?.split("\n---")[0];
  assert.ok(metadata, result.text);
  assert.deepEqual(metadata.trim().split("\n").sort(), [
    "- author: Ada",
    "- keywords: one, two",
    "- og:image: /share.png",
    "- og:title: Home, shared",
    "- robots: noindex",
  ]);
});

test("deepcrawl_crawl lists image URLs when includeImages is true, and only then", async () => {
  const withImages = await call(client, "deepcrawl_crawl", { url: `${site.origin}/`, maxPages: 2, includeImages: true });
  assert.match(withImages.text, new RegExp(`\\*\\*Images:\\*\\*\\n- ${site.origin}/a\\.png\\n`));
  assert.match(withImages.text, new RegExp(`\\*\\*Images:\\*\\*\\n- ${site.origin}/b\\.png\\n`));

  const without = await call(client, "deepcrawl_crawl", { url: `${site.origin}/`, maxPages: 2 });
  assert.match(without.text, /^# Crawl finished: 2 pages/);
  assert.doesNotMatch(without.text, /\*\*Images:\*\*/);
  assert.doesNotMatch(without.text, /a\.png\n/);
});
