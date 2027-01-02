// Exercise the production-test tools as child processes and real loopback HTTP.
// A synthetic build CLI replaces Vite; the real app journeys separately exercise
// the actual Vite output and React application in Playwright.
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { createServer } = require('node:http');
const { once } = require('node:events');
const { test } = require('node:test');

const root = path.resolve(__dirname, '../..');
const productionServer = path.join(root, 'app/scripts/serve-e2e-production.cjs');
const proofScript = path.join(root, 'app/scripts/e2e-build-provenance.cjs');
const entry = path.join(root, 'app/scripts/run-browser-e2e.cjs');
const fixtureBuild = `const fs=require('node:fs');const path=require('node:path');
if(process.argv.slice(2).join(' ')!=='run build:verify')throw new Error('Expected real build:verify invocation');
if(fs.existsSync('fail-build'))process.exit(7);
if(fs.existsSync('mutate-during-build'))fs.appendFileSync('src/main.ts','changed');
fs.mkdirSync('dist/assets',{recursive:true});fs.mkdirSync('dist/.vite',{recursive:true});
fs.writeFileSync('dist/index.html','<!doctype html><script type="module" src="/assets/index.js"></script>');
fs.writeFileSync('dist/assets/index.js','document.body.dataset.compiled="fixture";');
fs.writeFileSync('dist/assets/pdf.worker.mjs','export const worker = true;');
fs.writeFileSync('dist/.vite/manifest.json',JSON.stringify({'index.html':{isEntry:true,file:'assets/index.js'}}));
`;

async function fixture(t) {
  const appRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'telegram-drive-browser-build-'));
  t.after(() => fs.rm(appRoot, { recursive: true, force: true }));
  await fs.mkdir(path.join(appRoot, 'src'));
  for (const [file, contents] of Object.entries({
    'package.json': JSON.stringify({ private: true, scripts: { 'build:verify': 'fixture' } }),
    'package-lock.json': '{}', 'index.html': '<div id="root"></div>',
    'vite.config.ts': 'export default {};', 'tsconfig.json': '{}',
    'src/main.ts': 'export const synthetic = true;', 'fixture-npm.cjs': fixtureBuild,
  })) await fs.writeFile(path.join(appRoot, file), contents);
  return appRoot;
}

async function run(args, options = {}) {
  const child = spawn(process.execPath, args, { cwd: root, ...options, stdio: ['ignore', 'pipe', 'pipe'] });
  let output = '';
  child.stdout.on('data', bytes => { output += bytes; });
  child.stderr.on('data', bytes => { output += bytes; });
  const timer = setTimeout(() => child.kill(), 10_000);
  try {
    const [code] = await once(child, 'close');
    return { code, output };
  } finally { clearTimeout(timer); }
}

function prepare(appRoot) {
  const code = 'require(' + JSON.stringify(proofScript) + ').prepareBuild(' + JSON.stringify(appRoot) + ')';
  return run(['-e', code], { env: { ...process.env, npm_execpath: path.join(appRoot, 'fixture-npm.cjs') } });
}

async function startServer(t, appRoot, port = 0) {
  const child = spawn(process.execPath, [productionServer, '--app-root', appRoot, '--port', String(port)], { cwd: root, stdio: ['ignore', 'pipe', 'pipe'] });
  let output = '';
  const closed = once(child, 'close');
  t.after(async () => { if (child.exitCode === null) child.kill(); await closed; });
  const origin = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => { child.kill(); reject(new Error('Production server did not become ready: ' + output)); }, 10_000);
    child.once('error', error => { clearTimeout(timer); reject(error); });
    child.once('close', code => { clearTimeout(timer); reject(new Error('Production server exited ' + code + ': ' + output)); });
    child.stdout.on('data', bytes => {
      output += bytes;
      const line = output.split(String.fromCharCode(10)).find(value => value.startsWith('[production-e2e-server] http://'));
      if (line) { clearTimeout(timer); resolve(line.split(' ')[1]); }
    });
    child.stderr.on('data', bytes => { output += bytes; });
  });
  return origin;
}

test('production-test server refuses missing builds before opening a socket', async t => {
  const appRoot = await fixture(t);
  const result = await run([productionServer, '--app-root', appRoot, '--port', '0']);
  assert.notEqual(result.code, 0);
  assert.match(result.output, /requires dist.index.html/);
  assert.doesNotMatch(result.output, /http:/);
});

test('production-test server exposes the verified compiled bytes and rejects source routes', async t => {
  const appRoot = await fixture(t);
  assert.equal((await prepare(appRoot)).code, 0);
  const origin = await startServer(t, appRoot);
  const index = await fetch(origin + '/');
  assert.equal(index.status, 200);
  assert.equal(await index.text(), await fs.readFile(path.join(appRoot, 'dist/index.html'), 'utf8'));
  const asset = await fetch(origin + '/assets/index.js');
  assert.equal(asset.status, 200);
  assert.equal(await asset.text(), await fs.readFile(path.join(appRoot, 'dist/assets/index.js'), 'utf8'));
  assert.equal(asset.headers.get('cache-control'), 'no-store');
  const worker = await fetch(origin + '/assets/pdf.worker.mjs');
  assert.equal(worker.status, 200);
  assert.equal(worker.headers.get('content-type'), 'text/javascript');
  assert.equal(await worker.text(), await fs.readFile(path.join(appRoot, 'dist/assets/pdf.worker.mjs'), 'utf8'));
  for (const route of ['/src/main.ts', '/@react-refresh', '/@vite/client', '/node_modules/fixture.js']) {
    assert.equal((await fetch(origin + route)).status, 404, route);
  }
  assert.equal((await fetch(origin + '/', { method: 'POST' })).status, 405);
  assert.equal((await fetch(origin + '/missing.js')).status, 404);
  assert.equal((await fetch(origin + '/_e2e/production-ready')).status, 200);
});

test('production-test server refuses a stale source or a modified compiled asset', async t => {
  const appRoot = await fixture(t);
  assert.equal((await prepare(appRoot)).code, 0);
  await fs.appendFile(path.join(appRoot, 'src/main.ts'), 'export const later = true;');
  const stale = await run([productionServer, '--app-root', appRoot, '--port', '0']);
  assert.notEqual(stale.code, 0); assert.match(stale.output, /build is stale/);
  assert.equal((await prepare(appRoot)).code, 0);
  await fs.appendFile(path.join(appRoot, 'dist/assets/index.js'), 'modified;');
  const modified = await run([productionServer, '--app-root', appRoot, '--port', '0']);
  assert.notEqual(modified.code, 0); assert.match(modified.output, /artifacts changed/);
});

test('failed or concurrent-edited builds invalidate the proof and cannot serve old output', async t => {
  const appRoot = await fixture(t);
  assert.equal((await prepare(appRoot)).code, 0);
  await fs.writeFile(path.join(appRoot, 'fail-build'), '');
  const failed = await prepare(appRoot);
  assert.notEqual(failed.code, 0); assert.match(failed.output, /build:verify failed/);
  const old = await run([productionServer, '--app-root', appRoot, '--port', '0']);
  assert.notEqual(old.code, 0); assert.match(old.output, /no verified current build/);
  await fs.unlink(path.join(appRoot, 'fail-build'));
  await fs.writeFile(path.join(appRoot, 'mutate-during-build'), '');
  const changed = await prepare(appRoot);
  assert.notEqual(changed.code, 0); assert.match(changed.output, /inputs changed/);
});

test('production-test server refuses to reuse a different server on its port', async t => {
  const appRoot = await fixture(t);
  assert.equal((await prepare(appRoot)).code, 0);
  const other = createServer((_, response) => response.end('foreign-server'));
  await new Promise(resolve => other.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => other.close(resolve)));
  const port = other.address().port;
  const result = await run([productionServer, '--app-root', appRoot, '--port', String(port)]);
  assert.notEqual(result.code, 0); assert.match(result.output, /EADDRINUSE/);
  assert.equal(await (await fetch('http://127.0.0.1:' + port)).text(), 'foreign-server');
});

test('both npm aliases collect the same complete dual-project suite', async () => {
  const manifest = JSON.parse(await fs.readFile(path.join(root, 'app/package.json'), 'utf8'));
  assert.equal(manifest.scripts.test, manifest.scripts['test:e2e']);
  const result = await run([entry, '--list', '--reporter=json']);
  assert.equal(result.code, 0, result.output);
  const report = JSON.parse(result.output);
  const journeys = [];
  function visit(suites) {
    for (const suite of suites || []) {
      for (const spec of suite.specs || []) {
        for (const test of spec.tests || []) journeys.push({ file: spec.file, title: spec.title, project: test.projectName, tags: spec.tags });
      }
      visit(suite.suites);
    }
  }
  visit(report.suites);
  assert.ok(journeys.length > 267, 'All original journeys plus the new regressions must be discovered.');
  assert.equal(new Set(journeys.map(journey => journey.file + ':' + journey.title)).size, journeys.length, 'No journey may be silently duplicated across modes.');
  for (const journey of journeys) {
    assert.equal(journey.project, journey.tags.includes('dev-fixture') ? 'dev-fixture' : 'production-journeys');
  }
  assert.equal(journeys.filter(journey => journey.file === 'release-site.spec.ts' && journey.project === 'dev-fixture').length, 4);
  assert.ok(journeys.some(journey => journey.file.endsWith('localization-catalogs.spec.ts') && journey.project === 'production-journeys'));
});
