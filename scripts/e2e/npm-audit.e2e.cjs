// Run the shipped audit checker and a controlled npm executable as child
// processes. The advisory service is synthetic; the launch and policy are real.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const checker = path.resolve(__dirname, '../check-npm-audit.cjs');
const identifier = 'GHSA-1234-abcd-5678';

function dated(offset) {
  return new Date(Date.now() + offset * 86_400_000).toISOString().slice(0, 10);
}
function report(advisories = []) {
  return {
    auditReportVersion: 2,
    vulnerabilities: advisories.length ? { fixture: {
      name: 'fixture', severity: 'high', via: advisories,
    } } : {},
    metadata: { vulnerabilities: { info: 0, low: 0, moderate: 0, high: advisories.length, critical: 0, total: advisories.length } },
  };
}
function advisory(id = identifier) {
  return { source: 123, severity: 'high', url: 'https://github.com/advisories/' + id };
}
function fixture(t, projectName = 'app') {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'td-npm-audit-e2e-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const scripts = path.join(directory, 'scripts');
  const policies = path.join(directory, 'dependency-policy');
  const bin = path.join(directory, 'npm wrapper with spaces');
  const project = path.join(directory, projectName);
  for (const folder of [scripts, policies, bin, project]) fs.mkdirSync(folder);
  const cli = path.join(scripts, 'check-npm-audit.cjs');
  fs.copyFileSync(checker, cli);
  const policyFile = path.join(policies, 'npm-audit-allowlist.json');
  const record = path.join(directory, 'npm-launch.json');
  const response = path.join(directory, 'npm-response.json');
  const npmFixture = path.join(bin, 'audit-fixture.cjs');
  fs.writeFileSync(npmFixture, [
    "const fs = require('node:fs');",
    "fs.writeFileSync(process.env.TD_AUDIT_RECORD, JSON.stringify({ args: process.argv.slice(2), cwd: process.cwd(), registry: process.env.npm_config_registry }));",
    "const reply = JSON.parse(fs.readFileSync(process.env.TD_AUDIT_RESPONSE, 'utf8'));",
    "process.stdout.write(reply.stdout); process.stderr.write(reply.stderr ?? '');",
    "process.exitCode = reply.status;",
  ].join('\n'));
  if (process.platform === 'win32') {
    fs.writeFileSync(path.join(bin, 'npm.cmd'), '@echo off\r\n"' + process.execPath + '" "%~dp0audit-fixture.cjs" %*\r\nexit /b %errorlevel%\r\n');
  } else {
    const quote = value => "'" + value.replaceAll("'", "'\"'\"'") + "'";
    fs.writeFileSync(path.join(bin, 'npm'), '#!/bin/sh\nexec ' + quote(process.execPath) + ' ' + quote(npmFixture) + ' "$@"\n', { mode: 0o755 });
  }
  const baseEnv = { ...process.env };
  const oldPath = process.env.PATH ?? process.env.Path ?? '';
  for (const key of Object.keys(baseEnv)) if (key.toLowerCase() === 'path') delete baseEnv[key];
  const env = { ...baseEnv, PATH: bin + path.delimiter + oldPath, TD_AUDIT_RECORD: record, TD_AUDIT_RESPONSE: response };
  function policy(advisories = {}, expires = dated(30)) {
    fs.writeFileSync(policyFile, JSON.stringify({ expires, advisories }));
  }
  function run(value = report(), status = 0, stderr = '') {
    if (fs.existsSync(record)) fs.unlinkSync(record);
    fs.writeFileSync(response, JSON.stringify({ stdout: typeof value === 'string' ? value : JSON.stringify(value), status, stderr }));
    const result = spawnSync(process.execPath, [cli, project], { cwd: directory, env, encoding: 'utf8', windowsHide: true, timeout: 10_000 });
    assert.ifError(result.error);
    return { ...result, launched: fs.existsSync(record) ? JSON.parse(fs.readFileSync(record, 'utf8')) : null };
  }
  policy();
  return { project, run, policy };
}

test('audit CLI launches the platform npm wrapper with exact arguments and its project directory', t => {
  const f = fixture(t);
  const result = f.run();
  assert.equal(result.status, 0, result.stderr + result.stdout);
  assert.deepEqual(result.launched.args, ['audit', '--json']);
  assert.equal(result.launched.cwd, f.project);
  assert.equal(result.launched.registry, process.env.npm_config_registry);
  assert.match(result.stdout, /Current advisories match/);
});

test('audit CLI refuses malformed, incomplete and advisory-service error reports', t => {
  const f = fixture(t);
  for (const [value, stderr] of [
    ['not valid JSON', 'controlled npm failure'],
    [{ error: { summary: 'Controlled advisory service unavailable' } }, ''],
    [{ ...report(), metadata: undefined }, ''],
    [{ ...report(), vulnerabilities: undefined }, ''],
    [{ ...report(), error: { summary: 'Controlled error with complete fields' } }, ''],
  ]) {
    const result = f.run(value, 1, stderr);
    assert.equal(result.status, 1, result.stderr + result.stdout);
    assert.deepEqual(result.launched.args, ['audit', '--json']);
    assert.doesNotMatch(result.stdout, /Current advisories match/);
    assert.match(result.stderr, /failure|unavailable|complete advisory report|Controlled error/i);
  }
});

test('audit CLI preserves reviewed exceptions and refuses new or stale advisory entries', t => {
  const f = fixture(t);
  const unknown = f.run(report([advisory()]), 1);
  assert.equal(unknown.status, 1, unknown.stderr + unknown.stdout);
  assert.match(unknown.stdout, /NEW.*GHSA-1234-abcd-5678/i);
  f.policy({ [identifier]: 'Controlled reviewed exception' });
  const reviewed = f.run(report([advisory()]), 1);
  assert.equal(reviewed.status, 0, reviewed.stderr + reviewed.stdout);
  assert.match(reviewed.stdout, /ALLOWED-BASELINE/);
  const stale = f.run();
  assert.equal(stale.status, 1, stale.stderr + stale.stdout);
  assert.match(stale.stderr, /STALE.*GHSA-1234-abcd-5678/i);
  assert.doesNotMatch(stale.stdout, /Current advisories match/);
});

test('audit CLI cannot apply app-only exceptions to another project or invoke npm with expired policy', t => {
  const f = fixture(t, 'another-project');
  f.policy({ [identifier]: 'Controlled reviewed exception' });
  const foreign = f.run(report([advisory()]), 1);
  assert.equal(foreign.status, 1, foreign.stderr + foreign.stdout);
  assert.match(foreign.stdout, /NEW.*GHSA-1234-abcd-5678/i);
  f.policy({}, dated(-1));
  const expired = f.run();
  assert.equal(expired.status, 1, expired.stderr + expired.stdout);
  assert.match(expired.stderr, /baseline expired/);
  assert.equal(expired.launched, null, 'Expired policy must fail before the npm process starts');
});
