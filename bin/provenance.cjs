'use strict';
// Where an update comes from, checked before the supervisor switches to it.
//
// npm verifies that the registry signed each package and that its provenance attestation
// is genuine (`npm audit signatures`). That proves a package was built by some GitHub
// Actions workflow, not by which one: anyone can publish with a genuine provenance from a
// repository of their own. So the attestation of each of our packages is read here, and it
// must name the repository and the workflow file our releases are published from, for the
// very archive npm installed.

const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const SLSA_PROVENANCE = 'https://slsa.dev/provenance/v1';
const GITHUB_WORKFLOW_BUILD = 'https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1';
// The first npm whose `audit signatures` verifies attestations as well as signatures.
const MIN_NPM = [9, 5, 0];

/** A refusal that will not go away by trying again: this version must never be started. */
class Untrusted extends Error {}

function atLeast(version, min) {
  const m = /^(\d+)\.(\d+)\.(\d+)/.exec(String(version).trim());
  if (!m) return false;
  for (let i = 0; i < 3; i++) if (Number(m[i + 1]) !== min[i]) return Number(m[i + 1]) > min[i];
  return true;
}

// How long npm is given to answer before it is stopped.
const COMMAND_TIMEOUT_MS = 2 * 60 * 1000;

/** On Windows npm is started through the shell, which splits a path at its spaces unless it is quoted. */
const quoted = (text) => (process.platform === 'win32' && /\s/.test(text) && !text.startsWith('"') ? `"${text}"` : text);

/** Runs a command and resolves with its exit code and what it wrote out. */
function run(command, args, options) {
  return new Promise((resolve, reject) => {
    const child = spawn(quoted(command), args, { ...options, stdio: ['ignore', 'pipe', 'ignore'], shell: process.platform === 'win32', windowsHide: true });
    let out = '';
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`${path.basename(command)} ${args[0]} gave no answer within ${COMMAND_TIMEOUT_MS / 1000} s`));
    }, COMMAND_TIMEOUT_MS);
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk) => { out += chunk; });
    child.on('error', (error) => { clearTimeout(timer); reject(error); });
    child.on('exit', (code) => { clearTimeout(timer); resolve({ code, out }); });
  });
}

/** True for the packages that must come from our own release workflow: the package and its platform packages. */
const isOurs = (name, pkg) => name === pkg || name.startsWith(`${pkg}-`);

/** The packages npm installed in `dir`, from the lock file it wrote: [{ name, version, sha512 }]. */
function installed(dir) {
  const lock = JSON.parse(fs.readFileSync(path.join(dir, 'package-lock.json'), 'utf8'));
  const found = [];
  for (const [where, entry] of Object.entries(lock.packages || {})) {
    if (!where.startsWith('node_modules/') || !fs.existsSync(path.join(dir, where))) continue;
    const name = where.slice(where.lastIndexOf('node_modules/') + 'node_modules/'.length);
    const m = /^sha512-(.+)$/.exec(entry.integrity || '');
    found.push({ name, version: entry.version, sha512: m ? Buffer.from(m[1], 'base64').toString('hex') : null });
  }
  return found;
}

/**
 * Checks what the registry attests about one package against what is expected of it.
 * `answer` is the body of /-/npm/v1/attestations/<name>@<version>. Throws Untrusted.
 */
function checkAttestation(pkg, answer, expected) {
  const id = `${pkg.name}@${pkg.version}`;
  if (!pkg.sha512) throw new Untrusted(`${id} has no sha512 integrity in the lock file`);
  const provenance = ((answer && answer.attestations) || []).find((a) => a && a.predicateType === SLSA_PROVENANCE);
  // Not for good: right after a release the registry may not serve the attestation yet.
  if (!provenance) throw new Error(`${id} has no provenance on the registry`);
  let statement;
  try {
    statement = JSON.parse(Buffer.from(provenance.bundle.dsseEnvelope.payload, 'base64').toString('utf8'));
  } catch {
    throw new Untrusted(`the provenance of ${id} cannot be read`);
  }
  const subjects = Array.isArray(statement.subject) ? statement.subject : [];
  if (!subjects.some((s) => s && s.digest && s.digest.sha512 === pkg.sha512)) {
    throw new Untrusted(`the provenance of ${id} is about another archive than the one installed`);
  }
  const build = (statement.predicate && statement.predicate.buildDefinition) || {};
  const workflow = (build.externalParameters && build.externalParameters.workflow) || {};
  if (build.buildType !== GITHUB_WORKFLOW_BUILD) throw new Untrusted(`${id} was not built by a GitHub Actions workflow`);
  if (workflow.repository !== expected.repository) {
    throw new Untrusted(`${id} was built from ${workflow.repository}, not from ${expected.repository}`);
  }
  if (workflow.path !== expected.workflow) {
    throw new Untrusted(`${id} was built by ${workflow.path}, not by ${expected.workflow}`);
  }
}

/**
 * Verifies the update npm installed in `dir`. Resolves when it can be trusted. Rejects
 * with Untrusted when what it says is wrong (another repository, another workflow,
 * another archive, a signature that is not genuine): it must never be started. Rejects
 * with any other error when something is missing or the check could not be made: the
 * update is not used either, and the check is worth another try later.
 *
 * options: { npm, dir, env, pkg, expected: { repository, workflow }, registry, fetch }
 */
async function verify(options) {
  const { npm, dir, env, pkg, expected, registry } = options;
  const get = options.fetch || fetch;
  if (!expected || !expected.repository || !expected.workflow) {
    throw new Error('update.json does not say which repository and workflow publish this package');
  }
  const version = await run(npm, ['--version'], { env });
  if (version.code !== 0 || !atLeast(version.out, MIN_NPM)) {
    throw new Error(`npm ${version.out.trim() || '?'} cannot verify provenance (npm ${MIN_NPM.join('.')} or later is needed)`);
  }
  const audit = await run(npm, ['audit', 'signatures', '--json'], { env, cwd: dir });
  let report;
  try {
    report = JSON.parse(audit.out);
  } catch {
    throw new Error(`npm audit signatures gave no report (exit ${audit.code})`);
  }
  const named = (list) => list.map((p) => `${p.name}@${p.version}`).join(', ');
  if (Array.isArray(report.invalid) && report.invalid.length > 0) {
    throw new Untrusted(`npm found a signature or an attestation that is not genuine: ${named(report.invalid)}`);
  }
  if (Array.isArray(report.missing) && report.missing.length > 0) {
    throw new Error(`npm found no registry signature for ${named(report.missing)}`);
  }
  if (audit.code !== 0 || !Array.isArray(report.invalid) || !Array.isArray(report.missing)) {
    throw new Error(`npm audit signatures failed (exit ${audit.code})`);
  }
  const ours = installed(dir).filter((p) => isOurs(p.name, pkg));
  if (!ours.some((p) => p.name === pkg)) throw new Error(`${pkg} is not in the lock file npm wrote`);
  for (const one of ours) {
    const res = await get(`${registry}/-/npm/v1/attestations/${encodeURIComponent(one.name)}@${encodeURIComponent(one.version)}`, {
      headers: { accept: 'application/json' },
      signal: AbortSignal.timeout(10000),
    });
    if (res.status === 404) throw new Error(`${one.name}@${one.version} has no provenance on the registry`);
    if (!res.ok) throw new Error(`the registry answered ${res.status} for the provenance of ${one.name}`);
    checkAttestation(one, await res.json(), expected);
  }
}

module.exports = { verify, checkAttestation, installed, isOurs, atLeast, quoted, Untrusted, MIN_NPM };
