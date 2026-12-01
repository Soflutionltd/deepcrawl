// The start-up line tells the truth about JavaScript rendering: ON only when Playwright's Chromium is there.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { call, connect, startSite, tempDir } from "./helpers.mjs";

const SERVER_ENTRY = fileURLToPath(new URL("../dist/index.js", import.meta.url));

/** Starts the server, returns what it wrote on stderr up to its "running on stdio" line, and stops it. */
function startupLog(env) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [SERVER_ENTRY], {
      env: { PATH: process.env.PATH ?? "", HOME: process.env.HOME ?? "", NO_UPDATE_NOTIFIER: "1", ...env },
      stdio: ["pipe", "ignore", "pipe"],
    });
    let log = "";
    child.stderr.on("data", (chunk) => {
      log += chunk;
      if (log.includes("running on stdio")) child.kill();
    });
    child.on("error", reject);
    child.on("close", () => resolve(log));
  });
}

test("without Playwright's Chromium, the log says JS rendering is off and how to get it, and jsRender still answers", async (t) => {
  try {
    await import("playwright");
  } catch {
    return t.skip("Playwright is not installed");
  }
  const temp = tempDir();
  const site = await startSite({ "/": "<html><head><title>Plain</title></head><body><main>plain content</main></body></html>" });
  const env = { PLAYWRIGHT_BROWSERS_PATH: temp.dir };
  try {
    const log = await startupLog(env);
    assert.match(log, /JS rendering: OFF/);
    assert.match(log, /npx playwright install chromium/);
    assert.doesNotMatch(log, /JS rendering: ON|JS rendering enabled/);

    const client = await connect({ ...env, DEEPCRAWL_ALLOW_PRIVATE: "1" });
    try {
      const result = await call(client, "deepcrawl_scrape", { url: `${site.origin}/`, jsRender: true });
      assert.equal(result.isError, false, result.text);
      assert.match(result.text, /plain content/);
    } finally {
      await client.close();
    }
  } finally {
    await site.close();
    temp.remove();
  }
});

test("with Playwright's Chromium, the log says JS rendering is on", async (t) => {
  let chromium;
  try {
    ({ chromium } = await import("playwright"));
  } catch {
    return t.skip("Playwright is not installed");
  }
  if (!existsSync(chromium.executablePath())) return t.skip("Playwright's Chromium is not installed");
  assert.match(await startupLog({}), /JS rendering: ON/);
});

test("the source silences no compiler or linter check", () => {
  const src = fileURLToPath(new URL("../src/", import.meta.url));
  for (const file of readdirSync(src)) {
    assert.doesNotMatch(readFileSync(join(src, file), "utf8"), /@ts-ignore|@ts-nocheck|@ts-expect-error|eslint-disable/, file);
  }
});
