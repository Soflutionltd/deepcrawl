// Shared by the tests: a local HTTP site on a random port of 127.0.0.1 (no test touches the real
// network), temporary folders, and an MCP client connected to the built server over stdio.
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const SERVER_ENTRY = fileURLToPath(new URL("../dist/index.js", import.meta.url));

/**
 * Starts a site. `routes` maps a path to a string (served as HTML), to
 * { status, headers, body }, or to a function of (request, response). `hits` lists the paths requested.
 */
export async function startSite(routes, host = "127.0.0.1") {
  const hits = [];
  const server = createServer((request, response) => {
    const path = request.url ?? "/";
    hits.push(path);
    const route = typeof routes === "function" ? routes : routes[path];
    if (route === undefined) {
      response.writeHead(404, { "content-type": "text/plain" }).end("not found");
    } else if (typeof route === "function") {
      route(request, response);
    } else if (typeof route === "string") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(route);
    } else {
      response.writeHead(route.status ?? 200, route.headers ?? {}).end(route.body ?? "");
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, host, resolve);
  });
  const { port } = server.address();
  return {
    port,
    origin: `http://${host.includes(":") ? `[${host}]` : host}:${port}`,
    hits,
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections();
        server.close(resolve);
      }),
  };
}

/** A new temporary folder, and the function that removes it. */
export function tempDir() {
  const dir = mkdtempSync(join(tmpdir(), "deepcrawl-test-"));
  return { dir, remove: () => rmSync(dir, { recursive: true, force: true }) };
}

/** Starts the built server with `env` on top of a minimal environment and returns a connected client. */
export async function connect(env = {}) {
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [SERVER_ENTRY],
    env: { PATH: process.env.PATH ?? "", HOME: process.env.HOME ?? "", NO_UPDATE_NOTIFIER: "1", ...env },
    stderr: "ignore",
  });
  const client = new Client({ name: "test", version: "0" });
  await client.connect(transport);
  return client;
}

/** Calls a tool and returns its text and whether it is an error. */
export async function call(client, name, args) {
  const result = await client.callTool({ name, arguments: args }, undefined, { timeout: 300_000 });
  return { text: result.content.map((part) => part.text).join("\n"), isError: result.isError === true };
}
