// Where deepcrawl_clone may write: only inside its output folder, and only in a folder that is new,
// empty, or already marked as created by deepcrawl.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { after, before, test } from "node:test";
import { call, connect, startSite, tempDir } from "./helpers.mjs";
import { CLONE_MARKER, localPathForUrl, prepareOutputDir, writeInside } from "../dist/files.js";

/** Every file and symbolic link under `dir`, as paths relative to it. */
function listFiles(dir, base = dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = join(dir, entry.name);
    return entry.isDirectory() ? listFiles(full, base) : [relative(base, full)];
  });
}

const PNG = { headers: { "content-type": "image/png" }, body: "png-bytes" };
let site;
let client;
let temp;

before(async () => {
  site = await startSite((request, response) => {
    if (request.url === "/") {
      response.writeHead(200, { "content-type": "text/html" }).end(`<html><head><title>Hostile</title>
        <link rel="stylesheet" href="%2e%2e/%2e%2e/up.css">
        <script src="/etc/x.js"></script>
        </head><body>
        <img src="../../x.png">
        <img src="/a/../../../../y.png">
        <img src="..%2f..%2fz.png">
        <img src="/b/..\\..\\w.png">
        <img src="/assets/a.png">
        <img src="/${CLONE_MARKER}">
        </body></html>`);
    } else {
      response.writeHead(200, PNG.headers).end(PNG.body);
    }
  });
  client = await connect({ DEEPCRAWL_ALLOW_PRIVATE: "1" });
  temp = tempDir();
});

after(async () => {
  await client.close();
  await site.close();
  temp.remove();
});

test("a URL becomes a relative path without '..', control characters or the marker's name", () => {
  assert.equal(localPathForUrl("http://h/"), "index.html");
  assert.equal(localPathForUrl("http://h/pricing"), "pricing/index.html");
  assert.equal(localPathForUrl("http://h/a/b.css?v=2"), "a/b.css");
  assert.equal(localPathForUrl("http://h/../../x.png"), "x.png");
  assert.equal(localPathForUrl("http://h/%2e%2e/%2E%2E/x.png"), "x.png");
  assert.equal(localPathForUrl("http://h/a/..%2f..%2fx.png"), "a/..%2f..%2fx.png");
  assert.equal(localPathForUrl("http://h/a\\..\\..\\x.png"), "x.png");
  assert.equal(localPathForUrl("http://h/a/b%00c.png"), "a/b%00c.png");
  assert.equal(localPathForUrl("http://h/C:/x.png"), "C_/x.png");
  assert.equal(localPathForUrl(`http://h/${CLONE_MARKER}`), `_${CLONE_MARKER}`);
  for (const url of ["http://h//etc/passwd.txt", "http://h/..;/x.js", "http://h/./.././x.js"]) {
    const path = localPathForUrl(url);
    assert.ok(!path.startsWith("/") && !path.split("/").includes(".."), `${url} -> ${path}`);
  }
});

test("a write that would leave the output folder is refused, and nothing is written", () => {
  const root = prepareOutputDir(join(temp.dir, "unit", "out"), { create: true });
  const outside = join(temp.dir, "unit", "outside");
  mkdirSync(outside);
  symlinkSync(outside, join(root, "link"));
  symlinkSync(join(outside, "target.txt"), join(root, "file-link.txt"));

  for (const path of ["../x.txt", "a/../../x.txt", "/etc/x.txt", "link/x.txt", "file-link.txt", ".."]) {
    assert.throws(() => writeInside(root, path, "data"), /Refused/, path);
  }
  writeInside(root, "a/b/c.txt", "data");
  assert.equal(readFileSync(join(root, "a/b/c.txt"), "utf8"), "data");
  assert.deepEqual(listFiles(outside), []);
  assert.deepEqual(listFiles(join(temp.dir, "unit")).sort(), [`out/${CLONE_MARKER}`, "out/a/b/c.txt", "out/file-link.txt", "out/link"].sort());
});

test("the output folder must be absolute, and new, empty or marked", () => {
  const base = join(temp.dir, "dirs");
  mkdirSync(base);
  assert.throws(() => prepareOutputDir("relative/out", { create: true }), /absolute path/);
  assert.throws(() => prepareOutputDir("~/out", { create: true }), /absolute path/);

  const used = join(base, "used");
  mkdirSync(used);
  writeFileSync(join(used, "notes.txt"), "mine");
  assert.throws(() => prepareOutputDir(used, { create: true }), /not empty and was not created by deepcrawl/);
  assert.deepEqual(readdirSync(used), ["notes.txt"]);

  const file = join(base, "file.txt");
  writeFileSync(file, "x");
  assert.throws(() => prepareOutputDir(file, { create: true }), /not a folder/);

  const fresh = join(base, "fresh", "deep");
  prepareOutputDir(fresh, { create: false });
  assert.equal(existsSync(fresh), false);
  prepareOutputDir(fresh, { create: true });
  assert.deepEqual(readdirSync(fresh), [CLONE_MARKER]);
  writeFileSync(join(fresh, "index.html"), "old");
  assert.doesNotThrow(() => prepareOutputDir(fresh, { create: true }));

  const empty = join(base, "empty");
  mkdirSync(empty);
  prepareOutputDir(empty, { create: true });
  assert.deepEqual(readdirSync(empty), [CLONE_MARKER]);
});

test("a site that serves '..', absolute and encoded paths writes nothing outside the output folder", async () => {
  const sandbox = join(temp.dir, "clone");
  const out = join(sandbox, "one", "two", "out");
  const result = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: out });
  assert.equal(result.isError, false, result.text);

  const written = listFiles(sandbox);
  assert.ok(written.length >= 7, written.join(", "));
  for (const path of written) assert.ok(path.startsWith("one/two/out/"), path);
  assert.ok(written.includes("one/two/out/index.html"));
  assert.ok(written.includes("one/two/out/etc/x.js"));
  assert.ok(written.includes("one/two/out/x.png"));
  assert.match(readFileSync(join(out, CLONE_MARKER), "utf8"), /deepcrawl_clone/);
});

test("a symbolic link inside the output folder is not followed", async () => {
  const sandbox = join(temp.dir, "symlink");
  const out = join(sandbox, "out");
  const outside = join(sandbox, "outside");
  mkdirSync(outside, { recursive: true });
  prepareOutputDir(out, { create: true });
  symlinkSync(outside, join(out, "assets"));

  const result = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: out });
  assert.equal(result.isError, false, result.text);
  assert.deepEqual(readdirSync(outside), []);
  assert.ok(existsSync(join(out, "index.html")));
});

test("an output folder that holds someone else's files is refused before any request", async () => {
  site.hits.length = 0;
  const home = join(temp.dir, "home");
  mkdirSync(join(home, ".git"), { recursive: true });
  writeFileSync(join(home, "index.html"), "my own page");

  const result = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: home });
  assert.equal(result.isError, true);
  assert.match(result.text, /not empty and was not created by deepcrawl/);
  assert.equal(readFileSync(join(home, "index.html"), "utf8"), "my own page");
  assert.deepEqual(readdirSync(home).sort(), [".git", "index.html"]);

  const relativeDir = await call(client, "deepcrawl_clone", { url: `${site.origin}/`, outputDir: "clones/out" });
  assert.equal(relativeDir.isError, true);
  assert.match(relativeDir.text, /absolute path/);
  assert.deepEqual(site.hits, []);
});

test("a refused URL leaves no folder behind", async () => {
  const out = join(temp.dir, "never-created");
  const result = await call(client, "deepcrawl_clone", { url: "file:///etc/hosts", outputDir: out });
  assert.equal(result.isError, true);
  assert.equal(existsSync(out), false);
});
