// End-to-end checks of the shipped CLI against isolated source/registration repositories.
// These exercise a child process and its filesystem contract, not internal parser exports.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const assert = require('node:assert/strict');
const { test, after } = require('node:test');

const checker = path.resolve(__dirname, '../check-ipc-contract.cjs');
const fixtures = [];
const normalSource = "import { invoke } from '@tauri-apps/api/core';\nexport const read = () => invoke('cmd_files');\n";
const normalRust = 'fn run() { tauri::generate_handler![commands::cmd_files]; }';
const quote = String.fromCharCode(96);
const dynamicTemplate = quote + 'cmd_transfer_$' + '{action}' + quote;

function fixture(source = normalSource, rust = normalRust, changes = {}) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'telegram-drive-ipc-e2e-'));
  fixtures.push(directory);
  fs.mkdirSync(path.join(directory, 'app/src'), { recursive: true });
  fs.mkdirSync(path.join(directory, 'app/src-tauri/src'), { recursive: true });
  fs.mkdirSync(path.join(directory, 'dependency-policy'), { recursive: true });
  fs.writeFileSync(path.join(directory, 'app/src/client.ts'), source);
  fs.writeFileSync(path.join(directory, 'app/src-tauri/src/lib.rs'), rust);
  const policy = { schemaVersion: 1, sources: [{ path: 'app/src' }], registries: ['app/src-tauri/src/lib.rs'], staticCommands: ['cmd_files'], finiteDynamic: [], compatibilityCommands: [], ...changes };
  fs.writeFileSync(path.join(directory, 'dependency-policy/ipc-contract.json'), JSON.stringify(policy));
  return directory;
}

function run(directory) {
  const result = spawnSync(process.execPath, [checker, '--root', directory], { cwd: directory, encoding: 'utf8', timeout: 20000 });
  assert.equal(result.error, undefined, 'CLI must complete without a child-process error');
  return { status: result.status, output: result.stdout + result.stderr, stdout: result.stdout };
}

function succeeds(directory) {
  const result = run(directory);
  assert.equal(result.status, 0, result.output);
  return JSON.parse(result.stdout);
}

function refuses(directory, message) {
  const result = run(directory);
  assert.equal(result.status, 1, result.output);
  assert.match(result.output, message);
}

after(() => {
  const temporary = fs.realpathSync(os.tmpdir());
  for (const directory of fixtures) {
    const resolved = fs.realpathSync(directory);
    assert.equal(path.dirname(resolved).toLowerCase(), temporary.toLowerCase());
    assert.match(path.basename(resolved), /^telegram-drive-ipc-e2e-/);
    fs.rmSync(resolved, { recursive: true, force: true });
  }
});

test('IPC CLI reads the real source files and ignores comments and quoted handler lookalikes', () => {
  const rust = '/* generate_handler![commands::cmd_hidden] */\nfn run() { let sample = "generate_handler![commands::cmd_hidden]"; tauri::generate_handler![commands::cmd_files]; }';
  const report = succeeds(fixture(normalSource, rust));
  assert.equal(report.registrationEntries, 1);
  assert.equal(report.handlerMacros, 1);
  assert.equal(report.sourceFiles, 1);
  assert.deepEqual(report.checkedPlatforms, ['windows', 'macos', 'linux', 'android', 'ios']);
});

test('IPC CLI refuses a missing native registration instead of treating an inventory as success', () => {
  refuses(fixture(normalSource, 'fn run() { tauri::generate_handler![commands::cmd_other]; }'), /Missing registration for cmd_files on windows/);
});

test('IPC CLI requires Windows feature handlers for packaged commands outside the scoped clients', () => {
  const changes = { requiredWindowsCommands: ['cmd_media_window_open'] };
  const windows = 'fn run() { tauri::generate_handler![commands::cmd_files, #[cfg(windows)] commands::cmd_media_window_open]; }';
  succeeds(fixture(normalSource, windows, changes));
  refuses(fixture(normalSource, windows.replace('cfg(windows)', 'cfg(unix)'), changes), /Missing Windows feature registration for cmd_media_window_open/);
});

test('IPC CLI retains occurrences and refuses duplicate active registrations', () => {
  refuses(fixture(normalSource, 'fn run() { tauri::generate_handler![commands::cmd_files, commands::cmd_files]; }'), /Duplicate registration for cmd_files on windows/);
});

test('IPC CLI accepts disjoint cfg branches and refuses a missing desktop platform branch', () => {
  const disjoint = 'fn run() { tauri::generate_handler![#[cfg(desktop)] commands::cmd_files, #[cfg(mobile)] commands::cmd_files]; }';
  const report = succeeds(fixture(normalSource, disjoint));
  assert.equal(report.registrationEntries, 2);
  assert.equal(report.cfgConditions, 2);
  refuses(fixture(normalSource, 'fn run() { tauri::generate_handler![#[cfg(target_os = "windows")] commands::cmd_files]; }'), /Missing registration for cmd_files on linux/);
});

test('IPC CLI tracks enclosing cfg scopes across every handler macro', () => {
  const rust = '#[cfg(target_os = "windows")] fn win() { tauri::generate_handler![commands::cmd_files]; }\n#[cfg(not(target_os = "windows"))] fn other() { tauri::generate_handler![commands::cmd_files]; }';
  const report = succeeds(fixture(normalSource, rust));
  assert.equal(report.handlerMacros, 2);
  const broken = '#[cfg(target_os = "windows")] fn win() { tauri::generate_handler![commands::cmd_files]; }\n#[cfg(target_os = "macos")] fn mac() { tauri::generate_handler![commands::cmd_files]; }';
  refuses(fixture(normalSource, broken), /Missing registration for cmd_files on linux/);
});

test('IPC CLI evaluates cfg_attr and refuses unsupported conditions', () => {
  const rust = 'fn run() { tauri::generate_handler![#[cfg_attr(target_os = "windows", cfg(target_os = "linux"))] commands::cmd_files]; }';
  refuses(fixture(normalSource, rust), /Missing registration for cmd_files on windows/);
  refuses(fixture(normalSource, 'fn run() { tauri::generate_handler![#[cfg(unsupported)] commands::cmd_files]; }'), /Unsupported cfg atom: unsupported/);
});

test('IPC CLI resolves a finite typed template and refuses a missing expanded command', () => {
  const source = "import { invoke } from '@tauri-apps/api/core';\nexport const control = (action: 'pause' | 'resume') => invoke(" + dynamicTemplate + ');';
  const changes = { staticCommands: [], finiteDynamic: [{ source: 'app/src/client.ts', template: dynamicTemplate, commands: ['cmd_transfer_pause', 'cmd_transfer_resume'] }] };
  const rust = 'fn run() { tauri::generate_handler![commands::cmd_transfer_pause, commands::cmd_transfer_resume]; }';
  assert.equal(succeeds(fixture(source, rust, changes)).finiteDynamic.length, 1);
  refuses(fixture(source, 'fn run() { tauri::generate_handler![commands::cmd_transfer_pause]; }', changes), /Missing registration for cmd_transfer_resume on windows/);
});

test('IPC CLI refuses an unbounded dynamic command and a stale finite-template contract', () => {
  const source = "import { invoke } from '@tauri-apps/api/core';\nexport const control = (action: string) => invoke(" + dynamicTemplate + ');';
  refuses(fixture(source, normalRust, { staticCommands: [] }), /Dynamic IPC command must have a finite string-literal type/);
  const finite = "import { invoke } from '@tauri-apps/api/core';\nexport const control = (action: 'pause') => invoke(" + dynamicTemplate + ');';
  refuses(fixture(finite, 'fn run() { tauri::generate_handler![commands::cmd_transfer_pause]; }', { staticCommands: [] }), /Finite dynamic IPC inventory changed/);
});

test('IPC CLI protects compatibility-only native commands even without a current call site', () => {
  const changes = { compatibilityCommands: ['cmd_legacy'] };
  succeeds(fixture(normalSource, 'fn run() { tauri::generate_handler![commands::cmd_files, commands::cmd_legacy]; }', changes));
  refuses(fixture(normalSource, normalRust, changes), /Missing compatibility registration for cmd_legacy on windows/);
});

test('IPC CLI notices renamed import aliases and stale static command manifests', () => {
  const alias = "import { invoke as native } from '@tauri-apps/api/core';\nexport const read = () => native('cmd_files');";
  succeeds(fixture(alias));
  refuses(fixture(alias, normalRust, { staticCommands: ['cmd_retired'] }), /Static IPC inventory changed/);
});

test('IPC CLI refuses an unknown cfg atom even inside a branch inactive on every platform', () => {
  const rust = 'fn run() { tauri::generate_handler![commands::cmd_files, #[cfg(all(desktop, mobile, unsupported))] commands::cmd_hidden]; }';
  refuses(fixture(normalSource, rust), /Unsupported cfg atom: unsupported/);
});

test('IPC CLI skips Rust character literals when locating handler delimiters', () => {
  succeeds(fixture(normalSource, "fn run() { let brace = '{'; tauri::generate_handler![commands::cmd_files]; }"));
});
