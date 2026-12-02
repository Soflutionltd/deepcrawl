#!/usr/bin/env node
// Has a deepcrawl executable read real pages, as an MCP client would, and checks that each
// one comes back with the words expected of it, once through a plain request and once
// through the engines that run JavaScript. The smoke test only shows that the executable
// starts; this one shows that it reads the web on the platform at hand.
// Usage: node scripts/read-page.mjs <path of the executable> <address>=<words expected> ...
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';

const ATTEMPTS = 3;
const PATIENCE_MS = 120_000;
const [executable, ...pages] = process.argv.slice(2);
if (!executable || pages.length === 0) {
  process.stderr.write('Usage: node scripts/read-page.mjs <path of the executable> <address>=<words expected> ...\n');
  process.exit(2);
}
const wanted = pages.map((page) => {
  const cut = page.lastIndexOf('=');
  if (cut < 1 || cut === page.length - 1 || !URL.canParse(page.slice(0, cut))) {
    process.stderr.write(`"${page}" is not <address>=<words expected>\n`);
    process.exit(2);
  }
  return { address: page.slice(0, cut), words: page.slice(cut + 1) };
});

const server = spawn(executable, [], { stdio: ['pipe', 'pipe', 'inherit'] });
const answers = createInterface({ input: server.stdout });
const waiting = new Map();
let asked = 0;
let closing = false;
const fail = (reason) => {
  process.stderr.write(`reading failed: ${reason}\n`);
  server.kill();
  process.exit(1);
};
answers.on('line', (line) => {
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return fail(`the server wrote a line that is not JSON: ${line.slice(0, 200)}`);
  }
  // Only an answer settles a question: a request of the server carries a method.
  if (message.method === undefined) waiting.get(message.id)?.(message);
});
server.on('error', (error) => fail(`the executable could not be started: ${error.message}`));
server.stdin.on('error', (error) => fail(`the server no longer listens: ${error.message}`));
const ended = new Promise((resolve) => server.on('exit', (code, signal) => resolve(code ?? signal)));
ended.then((code) => {
  if (!closing) fail(`the server ended with ${code} before its input was closed`);
});
// Each question has its own patience, so a slow page is named instead of the whole run.
const ask = (method, params, about = method) =>
  new Promise((resolve) => {
    asked += 1;
    const id = asked;
    const patience = setTimeout(() => fail(`no answer within ${PATIENCE_MS / 1000} s for ${about}`), PATIENCE_MS);
    waiting.set(id, (message) => {
      clearTimeout(patience);
      waiting.delete(id);
      resolve(message);
    });
    server.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
  });

await ask('initialize', {
  protocolVersion: '2025-06-18',
  capabilities: {},
  clientInfo: { name: 'deepcrawl-read-page', version: '1.0.0' },
});
server.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);

// A page of the public web can fail for a moment: it is asked again before the platform is blamed.
const read = async ({ address, words }, jsRender) => {
  let refusal = '';
  for (let attempt = 1; attempt <= ATTEMPTS; attempt += 1) {
    const started = Date.now();
    const answer = await ask('tools/call', { name: 'deepcrawl_scrape', arguments: { url: address, jsRender } }, address);
    const text = (answer.result?.content ?? []).map((part) => part.text ?? '').join('\n');
    if (answer.error) refusal = answer.error.message;
    else if (answer.result?.isError) refusal = text.slice(0, 300);
    else if (!text.includes(words)) refusal = `"${words}" is not in the ${text.length} characters read`;
    else {
      const engine = /\*\*Engine:\*\* (\S+)/.exec(text)?.[1] ?? 'unknown';
      if (jsRender && engine === 'http') return fail(`${address} was asked with jsRender and read by http`);
      return `${address}: ${text.length} characters, engine ${engine}, ${Date.now() - started} ms`;
    }
    process.stderr.write(`${address}, attempt ${attempt} of ${ATTEMPTS}: ${refusal}\n`);
  }
  return fail(`${address} could not be read: ${refusal}`);
};
for (const page of wanted) {
  process.stdout.write(`${await read(page, false)}\n`);
  process.stdout.write(`${await read(page, true)}\n`);
}

closing = true;
server.stdin.end();
const code = await ended;
if (code !== 0) fail(`the server ended with ${code} when its input was closed`);
