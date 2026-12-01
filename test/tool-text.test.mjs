// What the agent reads from the server (tool descriptions, parameter descriptions, result labels,
// error messages) is in English, without slogans, emoji or references to other products.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { call, connect, startSite, tempDir } from "./helpers.mjs";

const FRENCH = /[àâçéèêëîïôûùüœ]|\b(erreurs?|dossier|défaut|termin|depuis|autres|taille|clonée?s|téléchargés|fichiers|ouvre|tronqué)\b/i;
const PROMOTION = /firecrawl|alternative|gratuit|free\b|perfect|parfait|idéal|ideal|competitor|concurrence|adapt|best\b|powerful|blazing/i;
const EMOJI = /\p{Extended_Pictographic}/u;

function assertPlainEnglish(text, where) {
  assert.doesNotMatch(text, FRENCH, where);
  assert.doesNotMatch(text, PROMOTION, where);
  assert.doesNotMatch(text, EMOJI, where);
}

let site;
let client;
let temp;

before(async () => {
  site = await startSite({
    "/": "<html><head><title>Home</title></head><body><main><p>Hello</p><a href='/missing'>missing</a><img src='/logo.png'></main></body></html>",
    "/logo.png": { headers: { "content-type": "image/png" }, body: "png" },
    "/sitemap.xml": { headers: { "content-type": "application/xml" }, body: "<urlset><url><loc>SITE/</loc></url></urlset>" },
  });
  client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  temp = tempDir();
});

after(async () => {
  await client.close();
  await site.close();
  temp.remove();
});

test("tool and parameter descriptions are plain English", async () => {
  const { tools } = await client.listTools();
  assert.deepEqual(tools.map((tool) => tool.name).sort(), ["deepcrawl_clone", "deepcrawl_crawl", "deepcrawl_map", "deepcrawl_scrape"]);
  for (const tool of tools) {
    assert.ok(tool.description.length > 40, tool.name);
    assertPlainEnglish(tool.description, tool.name);
    for (const [name, schema] of Object.entries(tool.inputSchema.properties)) {
      assert.ok(schema.description, `${tool.name}.${name} has a description`);
      assertPlainEnglish(schema.description, `${tool.name}.${name}`);
    }
  }
});

test("results and errors are plain English", async () => {
  const url = `${site.origin}/`;
  const scrape = await call(client, "deepcrawl_scrape", { url });
  const crawl = await call(client, "deepcrawl_crawl", { url, maxPages: 2 });
  const map = await call(client, "deepcrawl_map", { url });
  const clone = await call(client, "deepcrawl_clone", { url, outputDir: join(temp.dir, "out") });
  for (const [name, result] of Object.entries({ scrape, crawl, map, clone })) {
    assert.equal(result.isError, false, `${name}: ${result.text}`);
    assertPlainEnglish(result.text.replaceAll(temp.dir, ""), name);
  }
  assert.match(crawl.text, /^# Crawl finished: 1 page/);
  assert.match(crawl.text, /## Errors\n- .*\/missing: HTTP 404/);
  assert.match(clone.text, /^# Clone finished/);
  assert.match(map.text, /\*\*Total URLs:\*\*/);

  for (const name of ["deepcrawl_scrape", "deepcrawl_crawl", "deepcrawl_map", "deepcrawl_clone"]) {
    const failed = await call(client, name, { url: "not a url", outputDir: join(temp.dir, "never") });
    assert.match(failed.text, /^(Error: |# Crawl finished: 0 pages)/, name);
    assertPlainEnglish(failed.text, name);
  }
});

test("the supervisor's header does not refer to another product", () => {
  const supervisor = readFileSync(join(import.meta.dirname, "..", "bin", "supervise.cjs"), "utf8");
  assert.doesNotMatch(supervisor, /McpHub/i);
});
