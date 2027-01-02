// Verify the complete extracted distribution, including assets embedded by Tauri.
const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { brotliDecompressSync } = require('node:zlib');
const { verifyBuild } = require('../app/scripts/e2e-build-provenance.cjs');
const app = path.resolve(__dirname, '../app');
const [executablePath, kind] = process.argv.slice(2);
if (!['installer', 'portable'].includes(kind)) throw new Error('Expected installer or portable');
const directory = path.dirname(path.resolve(executablePath));
const sha256 = data => createHash('sha256').update(data).digest('hex');

// Inspect the complete extracted payload, including NSIS plugin resources.
const allowed = new Set([path.basename(executablePath), 'LICENSE', 'FORK_NOTICE', 'THIRD_PARTY_NOTICES.txt']);
if (kind === 'portable') {
  for (const name of ['Start.cmd', 'Start.ps1', 'FORK_WINDOWS_RELEASE.md']) allowed.add(name);
} else {
  allowed.add(path.join('$PLUGINSDIR', 'Start.ps1'));
  allowed.add(path.join('$PLUGINSDIR', 'nsExec.dll'));
}
for (const name of allowed) {
  if (!fs.statSync(path.join(directory, name)).isFile()) throw new Error('Missing package file: ' + name);
}
if (kind === 'installer') {
  // The Windows installer uses NSIS helpers for the wizard and prerequisite checks.
  allowed.add('$PLUGINSDIR');
  allowed.add('uninstall.exe');
  for (const file of ['System.dll', 'modern-wizard.bmp', 'nsDialogs.dll', 'nsis_tauri_utils.dll',
    'StartMenu.dll']) allowed.add(path.join('$PLUGINSDIR', file));
}
for (const name of fs.readdirSync(directory, { recursive: true })) {
  if (!allowed.has(name)) throw new Error('Unexpected Windows package dependency or file: ' + name);
}

const exe = fs.readFileSync(executablePath);
if (!exe.includes('https://api.github.com/repos/wanqiua/Telegram-Drive')) {
  throw new Error('Missing Windows fork update endpoint.');
}
const identifier = 'io.github.wanqiua.telegramdrive' + (kind === 'portable' ? '.portable' : '');
for (const service of ['telegram-api', 'proxy']) {
  if (!exe.includes(identifier + '.' + service)) throw new Error('Incorrect credential namespace for ' + kind);
}
const peHeader = exe.readUInt32LE(0x3c);
if (exe.readUInt16LE(peHeader + 4) !== 0x8664 || exe.readBigUInt64LE(peHeader + 24 + 72) < 8388608n) {
  throw new Error('Expected Windows x64 with at least 8 MiB of stack reserve');
}

// The browser E2E build and both Tauri builds must agree, even with a warm Cargo cache.
const proof = verifyBuild(app);
const assets = path.join(app, 'dist/assets');
const scripts = fs.readdirSync(assets).filter(name => name.endsWith('.js'));
const missing = new Map();
const source = scripts.map(name => {
  if (!exe.includes('/assets/' + name)) throw new Error('Missing embedded asset: ' + name);
  const bytes = fs.readFileSync(path.join(assets, name));
  missing.set(sha256(bytes), name);
  return bytes.toString('utf8');
}).join('\n');
const build = path.join(app, 'src-tauri/target/x86_64-pc-windows-msvc/release/build');
for (const file of fs.globSync('app-*/out/tauri-codegen-assets/*.js', { cwd: build })) {
  const compressed = fs.readFileSync(path.join(build, file));
  const digest = sha256(brotliDecompressSync(compressed));
  if (missing.has(digest) && exe.includes(compressed)) missing.delete(digest);
}
if (missing.size) throw new Error('Embedded JavaScript differs from the tested build: ' + [...missing.values()].join(', '));

const required = require('../dependency-policy/ipc-contract.json').requiredWindowsCommands;
const invoked = new Set(source.match(/\bcmd_[a-z0-9_]+/g));
if (!process.env.VITE_FORK_COMMIT || !process.env.VITE_FORK_REVISION ||
    !source.includes(process.env.VITE_FORK_COMMIT) || !source.includes(process.env.VITE_FORK_REVISION) ||
    !source.includes('Drive for Telegram - Wanqiua') || !exe.includes('/media-window.html')) {
  throw new Error('Missing fork identity, revision or media window');
}
for (const command of required) {
  if (!invoked.has(command)) throw new Error('Missing Windows feature: ' + command);
}
if ([...invoked].some(command => command.includes('supporter') || command === 'cmd_submit_crash_report')) {
  throw new Error('Retired supporter or crash reporting code in packaged build');
}
console.log('[Windows ' + kind + '] ' + scripts.length + ' embedded scripts, ' + required.length +
  ' feature commands and dependency-free package contents verified. Build ' + proof.artifactHash);
