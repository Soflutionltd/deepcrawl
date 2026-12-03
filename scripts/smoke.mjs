#!/usr/bin/env node
// Starts a deepcrawl executable as an MCP client does and checks that it answers:
// its name, its version and its tools. No page is read.
// Usage: node scripts/smoke.mjs <path of the executable>
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const TOOLS = [
  'deepcrawl_batch',
  'deepcrawl_clone',
  'deepcrawl_crawl',
  'deepcrawl_extract',
  'deepcrawl_interact',
  'deepcrawl_map',
  'deepcrawl_scrape',
  'deepcrawl_screenshot',
  'deepcrawl_search',
  'deepcrawl_track',
];
const expected = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')).version;
const executable = process.argv[2];
if (!executable) {
  process.stderr.write('Usage: node scripts/smoke.mjs <path of the executable>\n');
  process.exit(2);
}

const server = spawn(executable, [], { stdio: ['pipe', 'pipe', 'inherit'] });
const answers = createInterface({ input: server.stdout });
const waiting = new Map();
answers.on('line', (line) => {
  const message = JSON.parse(line);
  waiting.get(message.id)?.(message);
});
const ask = (id, method, params) =>
  new Promise((resolve) => {
    waiting.set(id, resolve);
    server.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
  });
const fail = (reason) => {
  process.stderr.write(`smoke test failed: ${reason}\n`);
  server.kill();
  process.exit(1);
};
const patience = setTimeout(() => fail('no answer within 30 s'), 30_000);
server.on('error', (error) => fail(`the executable could not be started: ${error.message}`));

const hello = await ask(1, 'initialize', {
  protocolVersion: '2025-06-18',
  capabilities: {},
  clientInfo: { name: 'deepcrawl-smoke', version: '1.0.0' },
});
const { name, version } = hello.result?.serverInfo ?? {};
if (name !== 'deepcrawl-mcp') fail(`the server calls itself "${name}"`);
if (version !== expected) fail(`the executable is version ${version}, package.json says ${expected}`);
server.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);

const listed = await ask(2, 'tools/list', {});
const tools = (listed.result?.tools ?? []).map((tool) => tool.name).sort();
if (JSON.stringify(tools) !== JSON.stringify(TOOLS)) fail(`tools listed: ${tools.join(', ')}`);

clearTimeout(patience);
const ended = new Promise((resolve) => server.on('exit', (code) => resolve(code)));
server.stdin.end();
const code = await ended;
if (code !== 0) fail(`the server ended with code ${code} when its input was closed`);
process.stdout.write(`${name} ${version}: ${tools.length} tools, clean exit\n`);
