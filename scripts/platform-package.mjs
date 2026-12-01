#!/usr/bin/env node
// Builds the npm package that carries the deepcrawl executable of one platform.
// Usage: node scripts/platform-package.mjs <rust target> <path of the executable> [output folder]
// Prints the folder of the package, ready for `npm pack` or `npm publish`.
import { chmodSync, copyFileSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

// The names Node gives a platform and an architecture, which is what the launcher looks for.
export const TARGETS = {
  'aarch64-apple-darwin': { os: 'darwin', cpu: 'arm64' },
  'x86_64-apple-darwin': { os: 'darwin', cpu: 'x64' },
  'x86_64-unknown-linux-gnu': { os: 'linux', cpu: 'x64', libc: 'glibc' },
  'aarch64-unknown-linux-gnu': { os: 'linux', cpu: 'arm64', libc: 'glibc' },
  'x86_64-pc-windows-msvc': { os: 'win32', cpu: 'x64' },
};

export const packageName = (target) => {
  const platform = TARGETS[target];
  if (!platform) {
    throw new Error(`unknown target "${target}": one of ${Object.keys(TARGETS).join(', ')}`);
  }
  return `deepcrawl-mcp-${platform.os}-${platform.cpu}`;
};

const invoked = process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1];
if (invoked) {
  const [target, binary, output = 'npm-platform'] = process.argv.slice(2);
  if (!target || !binary) {
    process.stderr.write('Usage: node scripts/platform-package.mjs <rust target> <executable> [output folder]\n');
    process.exit(2);
  }
  const root = join(dirname(fileURLToPath(import.meta.url)), '..');
  const main = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
  const name = packageName(target);
  const platform = TARGETS[target];
  if (main.optionalDependencies?.[name] !== main.version) {
    throw new Error(`package.json must list ${name} at ${main.version} in optionalDependencies`);
  }
  const folder = join(output, name);
  const executable = platform.os === 'win32' ? 'deepcrawl-mcp.exe' : 'deepcrawl-mcp';
  rmSync(folder, { recursive: true, force: true });
  mkdirSync(join(folder, 'bin'), { recursive: true });
  copyFileSync(binary, join(folder, 'bin', executable));
  chmodSync(join(folder, 'bin', executable), 0o755);
  for (const file of ['LICENSE', 'NOTICE']) copyFileSync(join(root, file), join(folder, file));
  writeFileSync(
    join(folder, 'README.md'),
    `# ${name}\n\nThe deepcrawl executable for ${platform.os} ${platform.cpu}. ` +
      'It is installed by [deepcrawl-mcp](https://www.npmjs.com/package/deepcrawl-mcp), which is the package to depend on.\n',
  );
  writeFileSync(
    join(folder, 'package.json'),
    JSON.stringify(
      {
        name,
        version: main.version,
        description: `The deepcrawl executable for ${platform.os} ${platform.cpu}.`,
        license: main.license,
        repository: main.repository,
        homepage: main.homepage,
        author: main.author,
        os: [platform.os],
        cpu: [platform.cpu],
        ...(platform.libc ? { libc: [platform.libc] } : {}),
        files: ['bin', 'LICENSE', 'NOTICE', 'README.md'],
      },
      null,
      2,
    ) + '\n',
  );
  process.stdout.write(`${folder}\n`);
}
