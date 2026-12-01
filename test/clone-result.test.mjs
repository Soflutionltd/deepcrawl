// What deepcrawl_clone reports: pages and assets that were really saved, and the failures apart.
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { call, connect, startSite, tempDir } from "./helpers.mjs";

const PNG = { headers: { "content-type": "image/png" }, body: "png-bytes" };
let site;
let client;
let temp;

before(async () => {
  site = await startSite({
    "/": `<html><body>
      <img src="/ok.png"><img src="/ok.png" class="again"><img src="/missing.png">
      <img src="data:image/gif;base64,R0lGODlhAQABAAAAACw=">
      <a href="/good">good</a><a href="/broken">broken</a>
    </body></html>`,
    "/ok.png": PNG,
    "/good": "<html><body>good page</body></html>",
    "/broken": { status: 500, body: "boom" },
  });
  client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  temp = tempDir();
});

after(async () => {
  await client.close();
  await site.close();
  temp.remove();
});

test("pages and assets that failed are not counted as saved, and are listed with the reason", async () => {
  const out = join(temp.dir, "counts");
  const result = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: out, depth: 1 });
  assert.equal(result.isError, false, result.text);
  assert.match(result.text, /\*\*Pages saved:\*\* 2\n/);
  assert.match(result.text, /\*\*Assets saved:\*\* 1\n/);
  assert.match(result.text, /\*\*Pages not saved:\*\* 1\n/);
  assert.match(result.text, /\*\*Assets not saved:\*\* 1\n/);
  assert.match(result.text, /## Pages not saved\n- http:\/\/127\.0\.0\.1:\d+\/broken: HTTP 500/);
  assert.match(result.text, /## Assets not saved\n- http:\/\/127\.0\.0\.1:\d+\/missing\.png: HTTP 404/);
  assert.doesNotMatch(result.text, /data:image/);

  assert.ok(existsSync(join(out, "ok.png")));
  assert.ok(existsSync(join(out, "good/index.html")));
  assert.equal(existsSync(join(out, "broken/index.html")), false);
  assert.equal(existsSync(join(out, "missing.png")), false);
  const html = readFileSync(join(out, "index.html"), "utf8");
  assert.equal(html.match(/src="ok\.png"/g).length, 2);
});
