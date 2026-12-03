// An update is only used when npm vouches for it and its provenance names our repository
// and our release workflow, for the very archive that was installed. No network here: npm
// and the registry are stand-ins.
import assert from 'node:assert/strict';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const require = createRequire(import.meta.url);
const { verify, checkAttestation, installed, isOurs, atLeast, Untrusted } = require('../bin/provenance.cjs');
const config = JSON.parse(readFileSync(new URL('../bin/update.json', import.meta.url), 'utf8'));

const unix = process.platform !== 'win32';
const EXPECTED = { repository: 'https://github.com/example/server', workflow: '.github/workflows/release.yml' };
const SHA = 'ab'.repeat(64);
const INTEGRITY = `sha512-${Buffer.from(SHA, 'hex').toString('base64')}`;

// What the registry answers for a package published with provenance.
function attested({ sha512 = SHA, repository = EXPECTED.repository, path = EXPECTED.workflow, buildType = 'https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1' } = {}) {
  const statement = {
    subject: [{ name: 'pkg:npm/server@1.2.3', digest: { sha512 } }],
    predicate: { buildDefinition: { buildType, externalParameters: { workflow: { ref: 'refs/heads/main', repository, path } } } },
  };
  return {
    attestations: [
      { predicateType: 'https://github.com/npm/attestation/tree/main/specs/publish/v0.1', bundle: {} },
      { predicateType: 'https://slsa.dev/provenance/v1', bundle: { dsseEnvelope: { payload: Buffer.from(JSON.stringify(statement)).toString('base64') } } },
    ],
  };
}
const PACKAGE = { name: 'server', version: '1.2.3', sha512: SHA };

test('the provenance of our releases is what update.json expects', () => {
  assert.deepEqual(config.provenance, {
    repository: 'https://github.com/Soflutionltd/deepcrawl',
    workflow: '.github/workflows/release.yml',
  });
});

test('a package built by our workflow from our repository is trusted', () => {
  checkAttestation(PACKAGE, attested(), EXPECTED);
});

test('a package is refused when its provenance is missing or names something else', () => {
  const refused = (answer, pattern, pkg = PACKAGE) =>
    assert.throws(() => checkAttestation(pkg, answer, EXPECTED), (error) => error instanceof Untrusted && pattern.test(error.message));
  refused(attested({ repository: 'https://github.com/someone/else' }), /built from https:\/\/github.com\/someone\/else/);
  // The same name under another owner, or a longer name, is another repository.
  refused(attested({ repository: 'https://github.com/example/server-fork' }), /built from/);
  refused(attested({ path: '.github/workflows/other.yml' }), /built by \.github\/workflows\/other\.yml/);
  refused(attested({ buildType: 'https://example.com/another-builder' }), /not built by a GitHub Actions workflow/);
  refused(attested({ sha512: 'cd'.repeat(64) }), /another archive/);
  refused(attested(), /no sha512 integrity/, { ...PACKAGE, sha512: null });
  refused({ attestations: [{ predicateType: 'https://slsa.dev/provenance/v1', bundle: { dsseEnvelope: { payload: 'not json' } } }] }, /cannot be read/);
});

test('a package without provenance is not trusted, and asked about again later', () => {
  // Not refused for good: the registry may not serve a new attestation at once.
  for (const answer of [{ attestations: [] }, {}, { attestations: [attested().attestations[0]] }]) {
    assert.throws(() => checkAttestation(PACKAGE, answer, EXPECTED), (error) => !(error instanceof Untrusted) && /has no provenance/.test(error.message));
  }
});

test('our packages are the package and its platform packages', () => {
  assert.ok(isOurs('server', 'server'));
  assert.ok(isOurs('server-darwin-arm64', 'server'));
  assert.ok(!isOurs('serverless', 'server'));
  assert.ok(!isOurs('other', 'server'));
});

test('npm must be recent enough to verify attestations', () => {
  assert.ok(atLeast('9.5.0', [9, 5, 0]));
  assert.ok(atLeast('11.6.2\n', [9, 5, 0]));
  assert.ok(!atLeast('9.4.9', [9, 5, 0]));
  assert.ok(!atLeast('8.19.4', [9, 5, 0]));
  assert.ok(!atLeast('', [9, 5, 0]));
});

// An installation as npm leaves it, and a stand-in for npm that answers as told.
function installation({ npmVersion = '11.6.2', report = '{"invalid":[],"missing":[]}', auditExit = 0, packages }) {
  const root = mkdtempSync(join(tmpdir(), 'deepcrawl-provenance-'));
  const dir = join(root, 'update');
  const lock = { packages: { '': {} } };
  for (const [name, entry] of Object.entries(packages)) {
    if (entry.present !== false) mkdirSync(join(dir, 'node_modules', name), { recursive: true });
    lock.packages[`node_modules/${name}`] = { version: '1.2.3', integrity: entry.integrity ?? INTEGRITY };
  }
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'package-lock.json'), JSON.stringify(lock));
  const npm = join(root, 'npm');
  writeFileSync(
    npm,
    `#!${process.execPath}\nif (process.argv[2] === '--version') { console.log(${JSON.stringify(npmVersion)}); process.exit(0); }\nprocess.stdout.write(${JSON.stringify(report)}); process.exit(${auditExit});\n`,
  );
  chmodSync(npm, 0o755);
  return { root, dir, npm };
}

// A registry that knows these packages, and records what it was asked.
function registry(answers) {
  const asked = [];
  const fetch = async (url) => {
    asked.push(url);
    const name = decodeURIComponent(url.slice(url.lastIndexOf('/') + 1)).replace(/@[^@]+$/, '');
    const answer = answers[name];
    if (answer === undefined) return { status: 404, ok: false, json: async () => ({}) };
    if (typeof answer === 'number') return { status: answer, ok: false, json: async () => ({}) };
    return { status: 200, ok: true, json: async () => answer };
  };
  return { fetch, asked };
}

const check = (made, fetch, expected = EXPECTED) =>
  verify({ npm: made.npm, dir: made.dir, env: process.env, pkg: 'server', expected, registry: 'https://registry.example', fetch });

test('an update is trusted when npm and the provenance of each of our packages agree', { skip: !unix }, async () => {
  // A platform package that npm skipped is in the lock file but not on disk: it is not asked about.
  const made = installation({ packages: { server: {}, 'server-darwin-arm64': {}, 'server-linux-x64': { present: false }, 'left-pad': {} } });
  try {
    const { fetch, asked } = registry({ server: attested(), 'server-darwin-arm64': attested() });
    await check(made, fetch);
    assert.deepEqual(asked, [
      'https://registry.example/-/npm/v1/attestations/server@1.2.3',
      'https://registry.example/-/npm/v1/attestations/server-darwin-arm64@1.2.3',
    ]);
    assert.deepEqual(installed(made.dir).map((p) => p.name), ['server', 'server-darwin-arm64', 'left-pad']);
  } finally {
    rmSync(made.root, { recursive: true, force: true });
  }
});

test('an update is refused for good when something is wrong with it', { skip: !unix }, async () => {
  const untrusted = async (options, answers, pattern) => {
    const made = installation(options);
    try {
      await assert.rejects(check(made, registry(answers).fetch), (error) => error instanceof Untrusted && pattern.test(error.message));
    } finally {
      rmSync(made.root, { recursive: true, force: true });
    }
  };
  const packages = { server: {}, 'server-darwin-arm64': {} };
  // The platform package, which holds the executable, from another repository.
  await untrusted({ packages }, { server: attested(), 'server-darwin-arm64': attested({ repository: 'https://github.com/someone/else' }) }, /server-darwin-arm64@1\.2\.3 was built from/);
  // npm itself found a bad signature or attestation.
  await untrusted(
    { packages, auditExit: 1, report: '{"invalid":[{"name":"server","version":"1.2.3","code":"EATTESTATIONVERIFY"}],"missing":[]}' },
    { server: attested(), 'server-darwin-arm64': attested() },
    /not genuine: server@1\.2\.3/,
  );
});

test('an update is left for a later try when the check could not be made', { skip: !unix }, async () => {
  const later = async (options, answers, pattern, expected = EXPECTED) => {
    const made = installation(options);
    try {
      await assert.rejects(check(made, registry(answers).fetch, expected), (error) => !(error instanceof Untrusted) && pattern.test(error.message));
    } finally {
      rmSync(made.root, { recursive: true, force: true });
    }
  };
  const packages = { server: {} };
  // Our package without provenance, as a stolen npm token would publish it: never used,
  // whichever of the two it is that lacks it.
  await later({ packages: { server: {}, 'server-darwin-arm64': {} } }, { 'server-darwin-arm64': attested() }, /server@1\.2\.3 has no provenance/);
  await later({ packages: { server: {}, 'server-darwin-arm64': {} } }, { server: attested() }, /server-darwin-arm64@1\.2\.3 has no provenance/);
  await later({ packages, auditExit: 1, report: '{"invalid":[],"missing":[{"name":"left-pad","version":"1.3.0"}]}' }, { server: attested() }, /no registry signature for left-pad@1\.3\.0/);
  await later({ packages, npmVersion: '8.19.4' }, { server: attested() }, /npm 8\.19\.4 cannot verify provenance/);
  await later({ packages, report: 'npm error something broke', auditExit: 1 }, { server: attested() }, /gave no report/);
  await later({ packages, report: '{"invalid":[],"missing":[]}', auditExit: 1 }, { server: attested() }, /npm audit signatures failed/);
  await later({ packages, report: '{}' }, { server: attested() }, /npm audit signatures failed/);
  await later({ packages }, { server: 503 }, /registry answered 503/);
  await later({ packages: { other: {} } }, {}, /server is not in the lock file/);
  await later({ packages }, { server: attested() }, /does not say which repository/, null);
  await later({ packages }, { server: attested() }, /does not say which repository/, { repository: EXPECTED.repository });
});
