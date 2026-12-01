#!/usr/bin/env node
// Starts the deepcrawl server, which is a native executable shipped in a package of
// its own for each platform (deepcrawl-mcp-<platform>-<architecture>), installed by npm
// as an optional dependency of this one.
//
// This file keeps the path of the server of deepcrawl-mcp 1.x: the supervisor of an
// installation made then starts `node dist/index.js` of whatever version it updates to.
import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';

const platformPackage = `deepcrawl-mcp-${process.platform}-${process.arch}`;
const executable = process.platform === 'win32' ? 'deepcrawl-mcp.exe' : 'deepcrawl-mcp';

let path;
try {
  path = createRequire(import.meta.url).resolve(`${platformPackage}/bin/${executable}`);
} catch {
  process.stderr.write(
    `deepcrawl-mcp: no executable for this system (${process.platform} ${process.arch}).\n` +
      `The package ${platformPackage} is not installed: either deepcrawl is not built for this ` +
      'system, or npm was told to skip optional dependencies (--omit=optional, --no-optional).\n',
  );
  process.exit(1);
}

// The server talks to the MCP client on this process's own input and output.
const server = spawn(path, process.argv.slice(2), { stdio: 'inherit', windowsHide: true });

// Asked to stop, the server quits the browser it started before it exits: the request is
// passed on, and this process waits for the server instead of dying first.
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.on(signal, () => server.kill(signal));
}

server.on('error', (error) => {
  process.stderr.write(`deepcrawl-mcp: ${path} could not be started: ${error.message}\n`);
  process.exit(1);
});
server.on('exit', (code, signal) => {
  if (signal) {
    // Ended by a signal: this process ends the same way, so that its parent sees it.
    for (const handled of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.removeAllListeners(handled);
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code ?? 1);
});
