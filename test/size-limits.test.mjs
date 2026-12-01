// Size limits: one response (DEEPCRAWL_MAX_RESPONSE_BYTES) and one operation (DEEPCRAWL_MAX_TOTAL_BYTES).
// A response is read as a stream and dropped as soon as it goes over, and the result says so.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { gzipSync } from "node:zlib";
import { call, connect, startSite, tempDir } from "./helpers.mjs";
import { BudgetExhaustedError, ByteBudget, ResponseTooLargeError, fetchGuarded, isBlockedAddress, readSizeLimits } from "../dist/net.js";

const OPEN = { allowPrivate: true, isBlocked: isBlockedAddress };
const page = (bytes, links = "") => `<html><head><title>T</title></head><body><main>${links}<p>${"x".repeat(bytes)}</p></main></body></html>`;

let site;
let sent;
let temp;

before(async () => {
  sent = { endless: 0 };
  site = await startSite({
    "/small": page(500),
    "/declared-big": { headers: { "content-type": "text/html" }, body: page(10_000) },
    // No Content-Length: 64 KiB chunks until the client goes away, 64 MiB at most.
    "/endless": (request, response) => {
      response.writeHead(200, { "content-type": "text/html" });
      const chunk = Buffer.alloc(64 * 1024, "a");
      const write = () => {
        while (sent.endless < 1024 && !response.destroyed) {
          sent.endless++;
          if (!response.write(chunk)) return response.once("drain", write);
        }
        response.end();
      };
      write();
    },
    "/bomb": { headers: { "content-type": "text/html", "content-encoding": "gzip" }, body: gzipSync(Buffer.alloc(5_000_000, "a")) },
    "/": `<html><body><img src="/small.png"><img src="/big.png">${page(100)}</body></html>`,
    "/small.png": { headers: { "content-type": "image/png" }, body: Buffer.alloc(300, 1) },
    "/big.png": { headers: { "content-type": "image/png" }, body: Buffer.alloc(10_000, 1) },
    "/chain/0": page(1500, Array.from({ length: 10 }, (_, index) => `<a href="/chain/${index + 1}">n</a>`).join("")),
    ...Object.fromEntries(Array.from({ length: 10 }, (_, index) => [`/chain/${index + 1}`, page(1500)])),
  });
  temp = tempDir();
});

after(async () => {
  await site.close();
  temp.remove();
});

test("a response over the limit is cut while it is read, whether or not it declares its length", async () => {
  const options = { timeoutMs: 5000, headers: {}, maxBytes: 2000, policy: OPEN };
  assert.equal((await fetchGuarded(`${site.origin}/small`, options)).status, 200);
  await assert.rejects(fetchGuarded(`${site.origin}/declared-big`, options), (error) => error instanceof ResponseTooLargeError && /2000 bytes \(DEEPCRAWL_MAX_RESPONSE_BYTES\)/.test(error.message));
  await assert.rejects(fetchGuarded(`${site.origin}/endless`, options), ResponseTooLargeError);
  await new Promise((resolve) => setTimeout(resolve, 200));
  assert.ok(sent.endless < 200, `the server stopped after ${sent.endless} chunks of 64 KiB`);
});

test("a compressed response is limited by its size after decompression", async () => {
  await assert.rejects(fetchGuarded(`${site.origin}/bomb`, { timeoutMs: 5000, headers: {}, maxBytes: 100_000, policy: OPEN }), ResponseTooLargeError);
  const whole = await fetchGuarded(`${site.origin}/bomb`, { timeoutMs: 5000, headers: {}, maxBytes: 6_000_000, policy: OPEN });
  assert.equal(whole.body.length, 5_000_000);
});

test("the budget of an operation is shared by its responses", async () => {
  const budget = new ByteBudget(1000);
  const options = { timeoutMs: 5000, headers: {}, maxBytes: 5000, budget, policy: OPEN };
  await fetchGuarded(`${site.origin}/small`, options);
  assert.ok(budget.used > 500 && budget.remaining > 0);
  await assert.rejects(fetchGuarded(`${site.origin}/small`, options), (error) => error instanceof BudgetExhaustedError && /1000 bytes \(DEEPCRAWL_MAX_TOTAL_BYTES\)/.test(error.message));
  await assert.rejects(fetchGuarded(`${site.origin}/small`, options), BudgetExhaustedError);
});

test("the limits come from the environment, and a wrong value is an error, not a silent default", () => {
  const saved = { ...process.env };
  try {
    delete process.env.DEEPCRAWL_MAX_RESPONSE_BYTES;
    delete process.env.DEEPCRAWL_MAX_TOTAL_BYTES;
    assert.deepEqual(readSizeLimits(), { maxResponseBytes: 10 * 1024 * 1024, maxTotalBytes: 100 * 1024 * 1024 });
    process.env.DEEPCRAWL_MAX_RESPONSE_BYTES = "2048";
    process.env.DEEPCRAWL_MAX_TOTAL_BYTES = "4096";
    assert.deepEqual(readSizeLimits(), { maxResponseBytes: 2048, maxTotalBytes: 4096 });
    for (const wrong of ["10MB", "-1", "0", "1.5", "abc"]) {
      process.env.DEEPCRAWL_MAX_RESPONSE_BYTES = wrong;
      assert.throws(() => readSizeLimits(), /Invalid DEEPCRAWL_MAX_RESPONSE_BYTES/, wrong);
    }
  } finally {
    process.env = saved;
  }
});

test("the tools report a response that is too large, and stop an operation that reaches its budget", async () => {
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1", DEEPCRAWL_MAX_RESPONSE_BYTES: "2000", DEEPCRAWL_MAX_TOTAL_BYTES: "5000" });
  try {
    const scrape = await call(client, "deepcrawl_scrape", { url: `${site.origin}/declared-big` });
    assert.equal(scrape.isError, true);
    assert.match(scrape.text, /Response larger than 2000 bytes \(DEEPCRAWL_MAX_RESPONSE_BYTES\)/);

    const out = join(temp.dir, "clone");
    const clone = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: out });
    assert.equal(clone.isError, false, clone.text);
    assert.match(clone.text, /\*\*Assets saved:\*\* 1\n/);
    assert.match(clone.text, /## Assets not saved\n- .*\/big\.png: Response larger than 2000 bytes/);
    assert.ok(existsSync(join(out, "small.png")));
    assert.equal(existsSync(join(out, "big.png")), false);

    site.hits.length = 0;
    const crawl = await call(client, "deepcrawl_crawl", { url: `${site.origin}/chain/0`, maxPages: 11 });
    assert.match(crawl.text, /Stopped: this operation reached its download limit of 5000 bytes \(DEEPCRAWL_MAX_TOTAL_BYTES\)/);
    const pages = Number(/# Crawl finished: (\d+) page/.exec(crawl.text)[1]);
    assert.ok(pages >= 1 && pages <= 3, `${pages} pages`);
    assert.ok(site.hits.length <= 6, `${site.hits.length} requests`);
  } finally {
    await client.close();
  }
});

test("a wrong limit in the environment is reported by the tool", async () => {
  const client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1", DEEPCRAWL_MAX_TOTAL_BYTES: "lots" });
  try {
    const scrape = await call(client, "deepcrawl_scrape", { url: `${site.origin}/small` });
    assert.equal(scrape.isError, true);
    assert.match(scrape.text, /Invalid DEEPCRAWL_MAX_TOTAL_BYTES="lots"/);
  } finally {
    await client.close();
  }
});

test("a page rendered by the browser is held to the same limits", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");

  const perResponse = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1", DEEPCRAWL_MAX_RESPONSE_BYTES: "2000" });
  const perOperation = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1", DEEPCRAWL_MAX_TOTAL_BYTES: "3000" });
  try {
    const big = await call(perResponse, "deepcrawl_scrape", { url: `${site.origin}/declared-big`, jsRender: true });
    assert.equal(big.isError, true);
    assert.match(big.text, /larger than 2000 bytes \(DEEPCRAWL_MAX_RESPONSE_BYTES\)/);

    const total = await call(perOperation, "deepcrawl_scrape", { url: `${site.origin}/declared-big`, jsRender: true });
    assert.equal(total.isError, true);
    assert.match(total.text, /download limit of 3000 bytes \(DEEPCRAWL_MAX_TOTAL_BYTES\)/);
  } finally {
    await perResponse.close();
    await perOperation.close();
  }
});
