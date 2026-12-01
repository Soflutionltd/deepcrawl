// The launcher is the only JavaScript left between npm and the server: it must find the
// executable of the platform, hand it the client's input and output, and end as it ends.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { TARGETS, packageName } from '../scripts/platform-package.mjs';

const launcher = fileURLToPath(new URL('../dist/index.js', import.meta.url));
const unix = process.platform !== 'win32';

// An installed deepcrawl-mcp, with a stand-in for the executable of this platform.
function installation(executableSource) {
  const root = mkdtempSync(join(tmpdir(), 'deepcrawl-launcher-'));
  const main = join(root, 'node_modules', 'deepcrawl-mcp');
  mkdirSync(join(main, 'dist'), { recursive: true });
  cpSync(launcher, join(main, 'dist', 'index.js'));
  writeFileSync(join(main, 'package.json'), JSON.stringify({ name: 'deepcrawl-mcp', type: 'module' }));
  if (executableSource !== null) {
    const platform = join(root, 'node_modules', `deepcrawl-mcp-${process.platform}-${process.arch}`);
    mkdirSync(join(platform, 'bin'), { recursive: true });
    writeFileSync(join(platform, 'package.json'), JSON.stringify({ name: `deepcrawl-mcp-${process.platform}-${process.arch}` }));
    const executable = join(platform, 'bin', 'deepcrawl-mcp');
    writeFileSync(executable, `#!${process.execPath}\n${executableSource}`);
    chmodSync(executable, 0o755);
  }
  return { root, entry: join(main, 'dist', 'index.js') };
}

test('the executable gets the arguments, the input and the output of the launcher', { skip: !unix }, () => {
  const { root, entry } = installation(
    "process.stdin.once('data', (line) => { process.stdout.write(`${process.argv.slice(2).join(',')}|${line}`); process.exit(7); });",
  );
  try {
    const run = spawnSync(process.execPath, [entry, '--one', 'two'], { input: 'hello\n', encoding: 'utf8' });
    assert.equal(run.stdout, '--one,two|hello\n');
    // The launcher ends with the code the server ended with.
    assert.equal(run.status, 7);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('asked to stop, the launcher passes it on and ends as the server ends', { skip: !unix }, async () => {
  const { root, entry } = installation(
    "process.on('SIGTERM', () => { process.stdout.write('stopping\\n'); process.exit(0); }); process.stdout.write('ready\\n'); setInterval(() => {}, 1000);",
  );
  try {
    const run = spawn(process.execPath, [entry], { stdio: ['ignore', 'pipe', 'inherit'] });
    let said = '';
    run.stdout.setEncoding('utf8');
    const ended = new Promise((resolve) => run.on('exit', (code, signal) => resolve({ code, signal })));
    await new Promise((resolve) => run.stdout.on('data', (text) => { said += text; if (said.includes('ready')) resolve(); }));
    run.kill('SIGTERM');
    assert.deepEqual(await ended, { code: 0, signal: null });
    assert.match(said, /stopping/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('a server ended by a signal ends the launcher the same way', { skip: !unix }, () => {
  const { root, entry } = installation("process.kill(process.pid, 'SIGKILL');");
  try {
    const run = spawnSync(process.execPath, [entry], { encoding: 'utf8' });
    assert.equal(run.signal, 'SIGKILL');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('without the package of the platform, the launcher fails and says which one is missing', () => {
  const { root, entry } = installation(null);
  try {
    const run = spawnSync(process.execPath, [entry], { encoding: 'utf8' });
    assert.equal(run.status, 1);
    assert.match(run.stderr, new RegExp(`deepcrawl-mcp-${process.platform}-${process.arch} is not installed`));
    assert.equal(run.stdout, '');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('the main package lists platform packages that can be built, at its own version', () => {
  const main = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  const buildable = Object.keys(TARGETS).map(packageName);
  const listed = Object.entries(main.optionalDependencies);
  assert.ok(listed.length > 0);
  for (const [name, version] of listed) {
    assert.ok(buildable.includes(name), `${name} is not a platform the packaging script knows`);
    // npm installs exactly the executable this version was released with.
    assert.equal(version, main.version);
  }
});
