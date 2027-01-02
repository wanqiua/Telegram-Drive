const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const cli = path.resolve(__dirname, "../migrate-windows-profile.ps1");
const proxyCli = path.resolve(__dirname, "../repair-windows-migrated-proxy.ps1");
const windows = { skip: process.platform !== "win32" };

function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "td-migration-e2e-"));
  const prefix = `td-migration-e2e.${randomUUID()}`;
  const sourceId = `${prefix}.old`, destinationId = `${prefix}.new`;
  const source = path.join(root, sourceId), destination = path.join(root, destinationId);
  fs.mkdirSync(source); fs.mkdirSync(destination);
  fs.writeFileSync(path.join(source, "config.json"), JSON.stringify({ api_id: "12345" }));
  const seed = spawnSync(process.execPath, ["--no-warnings", "-e", `
const { DatabaseSync } = require("node:sqlite");
const db = new DatabaseSync(process.argv[1]);
db.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE account (owner INTEGER, fixture TEXT);");
db.prepare("INSERT INTO account VALUES (?, ?)").run(101, "controlled-account");
process.exit(0); // Deliberate child exit preserves committed WAL for recovery.
`, path.join(source, "telegram.session")], { encoding: "utf8" });
  assert.equal(seed.status, 0, seed.stderr);
  fs.writeFileSync(path.join(source, "settings.json"), "old-settings");
  fs.mkdirSync(path.join(source, "encryption"));
  fs.writeFileSync(path.join(source, "encryption/vault.v2"), "controlled-encrypted-vault");
  fs.mkdirSync(path.join(source, "workspace/offline"), { recursive: true });
  fs.writeFileSync(path.join(source, "workspace/offline/data.bin"), Buffer.from([0, 255, 13, 10]));
  fs.writeFileSync(path.join(destination, "settings.json"), "new-settings-before-migration");
  const args = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", cli,
    "-DataParent", root, "-SourceIdentifier", sourceId, "-DestinationIdentifier", destinationId];
  const runShell = (shell, ...extra) => {
    const result = spawnSync(shell, [...args, ...extra], { encoding: "utf8", timeout: 30000 });
    assert.ifError(result.error); return result;
  };
  const run = (...extra) => runShell("powershell.exe", ...extra);
  // The fixture drives the real Windows credential store with random targets.
  const credential = (action, which, value = "", account = "api-hash-v1", service = "telegram-api") => {
    const script = path.join(root, "credential-fixture.ps1");
    fs.writeFileSync(script, `try { & $env:TD_MIGRATION_CLI -DataParent $env:TD_MIGRATION_PARENT -SourceIdentifier $env:TD_MIGRATION_OLD -DestinationIdentifier $env:TD_MIGRATION_NEW | Out-Null } catch { }
$target = $env:TD_MIGRATION_ACCOUNT + "." + $env:TD_MIGRATION_ID + "." + $env:TD_MIGRATION_SERVICE
switch ($env:TD_MIGRATION_ACTION) {
  seed { [TelegramDriveMigration.Credentials]::Write($target, $env:TD_MIGRATION_ACCOUNT, [Text.Encoding]::Unicode.GetBytes($env:TD_MIGRATION_VALUE)) }
  read { $entry = [TelegramDriveMigration.Credentials]::Read($target); if ($null -ne $entry) { try { [Text.Encoding]::Unicode.GetString($entry.Blob) } finally { $entry.Dispose() } } }
  delete { [TelegramDriveMigration.Credentials]::Delete($target) }
  cleanup {
    foreach ($id in @($env:TD_MIGRATION_OLD, $env:TD_MIGRATION_NEW)) {
      foreach ($account in @("api-hash-v1", "api-hash-v2-202")) { [TelegramDriveMigration.Credentials]::Delete("$account.$id.telegram-api") }
      [TelegramDriveMigration.Credentials]::Delete("proxy-password-v1.$id.proxy")
    }
  }
}
`);
    // After a conflicting credential is seeded, the preview refuses; continue
    // only to load the same public Win32 helper for fixture cleanup/readback.
    const result = spawnSync("powershell.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script], {
      encoding: "utf8", timeout: 30000, env: { ...process.env, TD_MIGRATION_CLI: cli,
        TD_MIGRATION_PARENT: root, TD_MIGRATION_OLD: sourceId, TD_MIGRATION_NEW: destinationId,
        TD_MIGRATION_ID: which === "old" ? sourceId : destinationId, TD_MIGRATION_ACTION: action, TD_MIGRATION_VALUE: value,
        TD_MIGRATION_ACCOUNT: account, TD_MIGRATION_SERVICE: service },
    });
    assert.ifError(result.error); return result;
  };
  t.after(() => {
    assert.equal(credential("cleanup", "old").status, 0);
    fs.rmSync(root, { recursive: true, force: true });
  });
  return { root, source, destination, run, runShell, credential };
}

test("Windows migration preview preserves files and does not create destination credentials", windows, t => {
  const f = fixture(t);
  assert.equal(f.credential("seed", "old", "fixture-only-secret").status, 0);
  const result = f.run();
  assert.equal(result.status, 0, result.stderr); assert.match(result.stdout, /PREVIEW/);
  assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "new-settings-before-migration");
  assert.equal(f.credential("read", "new").stdout.trim(), "");
  assert.equal(fs.readdirSync(f.root).filter(name => name.startsWith("telegram-drive-migration-")).length, 0);
  assert.doesNotMatch(result.stdout + result.stderr, /fixture-only-secret/);
});

test("Windows migration copies WAL, vault and offline bytes, backs up the target and is repeatable", windows, t => {
  const f = fixture(t);
  assert.equal(f.credential("seed", "old", "fixture-only-secret").status, 0);
  const result = f.run("-Apply");
  assert.equal(result.status, 0, result.stderr); assert.match(result.stdout, /MIGRATION COMPLETE/);
  for (const name of ["telegram.session", "telegram.session-wal", "encryption/vault.v2", "workspace/offline/data.bin"]) {
    assert.deepEqual(fs.readFileSync(path.join(f.destination, name)), fs.readFileSync(path.join(f.source, name)));
  }
  const backups = fs.readdirSync(f.root).filter(name => name.startsWith("telegram-drive-migration-"));
  assert.equal(backups.length, 1);
  assert.equal(fs.readFileSync(path.join(f.root, backups[0], "previous-profile/settings.json"), "utf8"), "new-settings-before-migration");
  assert.equal(f.credential("read", "new").stdout.trim(), "fixture-only-secret");
  assert.equal(f.credential("read", "old").stdout.trim(), "fixture-only-secret");
  const verify = spawnSync(process.execPath, ["--no-warnings", "-e", `
const { DatabaseSync } = require("node:sqlite");
const db = new DatabaseSync(process.argv[1]);
console.log(JSON.stringify(db.prepare("SELECT owner, fixture FROM account").get())); db.close();
`, path.join(f.destination, "telegram.session")], { encoding: "utf8" });
  assert.equal(verify.status, 0, verify.stderr);
  assert.deepEqual(JSON.parse(verify.stdout), { owner: 101, fixture: "controlled-account" });
  assert.doesNotMatch(result.stdout + result.stderr, /fixture-only-secret/);
  fs.writeFileSync(path.join(f.destination, "settings.json"), "settings-after-use");
  assert.equal(f.run("-Apply").status, 0);
  assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "settings-after-use");
  assert.equal(fs.readdirSync(f.root).filter(name => name.startsWith("telegram-drive-migration-")).length, 1);
});

test("Windows migration refuses another signed-in destination without overwriting it", windows, t => {
  const f = fixture(t);
  fs.writeFileSync(path.join(f.destination, "telegram.session"), "different-account");
  const result = f.run("-Apply");
  assert.notEqual(result.status, 0); assert.match(result.stderr, /already contains account/);
  assert.equal(fs.readFileSync(path.join(f.destination, "telegram.session"), "utf8"), "different-account");
});

test("Windows migration refuses conflicting secure credentials before copying files", windows, t => {
  const f = fixture(t);
  assert.equal(f.credential("seed", "old", "old-fixture-secret").status, 0);
  assert.equal(f.credential("seed", "new", "different-fixture-secret").status, 0);
  const result = f.run("-Apply");
  assert.notEqual(result.status, 0); assert.match(result.stderr, /credential conflict/i);
  assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "new-settings-before-migration");
  assert.equal(f.credential("read", "new").stdout.trim(), "different-fixture-secret");
  assert.doesNotMatch(result.stdout + result.stderr, /old-fixture-secret|different-fixture-secret/);
});

test("Windows migration refuses source junctions and never copies outside the profile", windows, t => {
  const f = fixture(t), outside = path.join(f.root, "outside");
  fs.mkdirSync(outside); fs.writeFileSync(path.join(outside, "private.txt"), "outside-data");
  fs.symlinkSync(outside, path.join(f.source, "linked"), "junction");
  const result = f.run("-Apply");
  assert.notEqual(result.status, 0); assert.match(result.stderr, /reparse point/i);
  assert.equal(fs.existsSync(path.join(f.destination, "linked")), false);
});

test("Windows migration preserves a source whose file is locked by another process", windows, t => {
  const f = fixture(t), holder = path.join(f.root, "locked.ps1");
  fs.writeFileSync(holder, `$h = [IO.File]::Open($env:TD_LOCKED_FILE, "Open", "ReadWrite", "None")
try { & $env:TD_MIGRATION_CLI -DataParent $env:TD_MIGRATION_PARENT -SourceIdentifier $env:TD_MIGRATION_OLD -DestinationIdentifier $env:TD_MIGRATION_NEW -Apply } finally { $h.Dispose() }
`);
  const result = spawnSync("powershell.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", holder], { encoding: "utf8", timeout: 30000,
    env: { ...process.env, TD_LOCKED_FILE: path.join(f.source, "telegram.session"), TD_MIGRATION_CLI: cli,
      TD_MIGRATION_PARENT: f.root, TD_MIGRATION_OLD: path.basename(f.source), TD_MIGRATION_NEW: path.basename(f.destination) } });
  assert.ifError(result.error); assert.notEqual(result.status, 0); assert.match(result.stderr, /locked|in use/i);
  assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "new-settings-before-migration");
});

test("Windows migration retains secondary account storage and copies its credential plus proxy password", windows, t => {
  const f = fixture(t);
  fs.mkdirSync(path.join(f.source, "profiles/202"), { recursive: true });
  fs.copyFileSync(path.join(f.source, "telegram.session"), path.join(f.source, "profiles/202/telegram.session"));
  fs.writeFileSync(path.join(f.source, "profiles/202/vault.v2"), "second-account-encrypted-vault");
  fs.writeFileSync(path.join(f.source, "profiles.json"), JSON.stringify({ primary_owner: 101, active_owner: 202,
    profiles: [{ owner_id: 101, api_id: 12345, session_rel_path: "telegram.session" },
      { owner_id: 202, api_id: 23456, session_rel_path: "profiles/202/telegram.session" }] }));
  assert.equal(f.credential("seed", "old", "secondary-fixture-secret", "api-hash-v2-202").status, 0);
  assert.equal(f.credential("seed", "old", "proxy-fixture-secret", "proxy-password-v1", "proxy").status, 0);
  const result = f.run("-Apply");
  assert.equal(result.status, 0, result.stderr);
  assert.equal(f.credential("read", "new", "", "api-hash-v2-202").stdout.trim(), "secondary-fixture-secret");
  assert.equal(f.credential("read", "new", "", "proxy-password-v1", "proxy").stdout.trim(), "proxy-fixture-secret");
  assert.deepEqual(fs.readFileSync(path.join(f.destination, "profiles/202/vault.v2")), fs.readFileSync(path.join(f.source, "profiles/202/vault.v2")));
  assert.equal(JSON.parse(fs.readFileSync(path.join(f.destination, "profiles.json"))).active_owner, 202);
  assert.doesNotMatch(result.stdout + result.stderr, /secondary-fixture-secret|proxy-fixture-secret/);
});

test("Windows migration rolls back files and newly created credentials after a filesystem failure", windows, async t => {
  const f = fixture(t);
  assert.equal(f.credential("seed", "old", "rollback-fixture-secret").status, 0);
  fs.writeFileSync(path.join(f.source, "large-fixture.bin"), Buffer.alloc(64 * 1024 * 1024, 42));
  const watcher = path.join(f.root, "inject-failure.ps1"), ready = path.join(f.root, "watcher-ready");
  fs.writeFileSync(watcher, `$ErrorActionPreference = "Stop"
$watcher = [IO.FileSystemWatcher]::new($env:TD_MIGRATION_PARENT, "telegram-drive-migration-*")
$watcher.EnableRaisingEvents = $true
[IO.File]::WriteAllText($env:TD_WATCHER_READY, "ready")
try {
  $event = $watcher.WaitForChanged([IO.WatcherChangeTypes]::Created, 30000)
  if ($event.TimedOut) { throw "No migration transaction appeared" }
  [IO.Directory]::CreateDirectory((Join-Path (Join-Path $env:TD_MIGRATION_PARENT $event.Name) "migration-report.json")) | Out-Null
} finally { $watcher.Dispose() }
`);
  const child = spawn("powershell.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", watcher], {
    stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, TD_MIGRATION_PARENT: f.root, TD_WATCHER_READY: ready } });
  let stderr = ""; child.stderr.on("data", value => { stderr += value; });
  const done = new Promise(resolve => child.on("close", resolve));
  t.after(() => { if (child.exitCode === null) child.kill(); });
  const deadline = Date.now() + 10000;
  while (!fs.existsSync(ready) && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(fs.existsSync(ready), stderr);
  const result = f.run("-Apply");
  assert.equal(await done, 0, stderr);
  assert.notEqual(result.status, 0); assert.doesNotMatch(result.stdout, /MIGRATION COMPLETE/);
  assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "new-settings-before-migration");
  assert.equal(fs.existsSync(path.join(f.destination, "telegram.session")), false);
  assert.equal(f.credential("read", "new").stdout.trim(), "");
  assert.equal(f.credential("read", "old").stdout.trim(), "rollback-fixture-secret");
  const backup = fs.readdirSync(f.root).find(name => name.startsWith("telegram-drive-migration-"));
  assert.ok(fs.existsSync(path.join(f.root, backup, "failed-profile/telegram.session")));
  assert.doesNotMatch(result.stdout + result.stderr, /rollback-fixture-secret/);
});

test("Windows migration refuses a running application process", windows, async t => {
  const f = fixture(t), executable = path.join(f.source, "app.exe");
  fs.copyFileSync(process.execPath, executable);
  const child = spawn(executable, ["-e", "console.log(123); setInterval(() => {}, 1000)"], { stdio: ["ignore", "pipe", "pipe"] });
  const done = new Promise(resolve => child.once("close", resolve));
  let timer;
  try {
    await Promise.race([new Promise(resolve => child.stdout.once("data", resolve)),
      new Promise((_, reject) => { timer = setTimeout(() => reject(new Error("Application fixture did not become ready")), 10000); })]);
    const result = f.run("-Apply");
    assert.notEqual(result.status, 0); assert.match(result.stderr, /application is running/i);
    assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "new-settings-before-migration");
  } finally { clearTimeout(timer); child.kill(); await done; }
});

test("Windows migration refuses malformed configuration without revealing its contents", windows, t => {
  const f = fixture(t);
  fs.writeFileSync(path.join(f.source, "config.json"), "{ private-fixture-secret-broken-json");
  const result = f.run("-Apply");
  assert.notEqual(result.status, 0); assert.match(result.stderr, /configuration is unreadable/i);
  assert.doesNotMatch(result.stdout + result.stderr, /private-fixture-secret/);
  assert.equal(fs.readFileSync(path.join(f.destination, "settings.json"), "utf8"), "new-settings-before-migration");
});

test("Windows migration also creates its private snapshot under PowerShell 7", windows, t => {
  const available = spawnSync("where.exe", ["pwsh.exe"], { encoding: "utf8" });
  if (available.status !== 0) return t.skip("PowerShell 7 is unavailable; its compatibility was not exercised");
  const f = fixture(t);
  const result = f.runShell(available.stdout.trim().split(/\r?\n/)[0], "-Apply");
  assert.equal(result.status, 0, result.stderr); assert.match(result.stdout, /MIGRATION COMPLETE/);
  assert.deepEqual(fs.readFileSync(path.join(f.destination, "encryption/vault.v2")), fs.readFileSync(path.join(f.source, "encryption/vault.v2")));
});

function proxyFixture(f) {
  fs.writeFileSync(path.join(f.destination, "network_settings.json"), JSON.stringify({
    proxy: { enabled: true, proxy_type: "system", host: "", port: 1080, username: "" },
    vpn: { enabled: false, preferred_dc: "auto", keep: "vpn-setting" },
  }));
  fs.writeFileSync(path.join(f.destination, "settings.json"), JSON.stringify({ settings: {
    proxyEnabled: true, proxyType: "system", proxyHost: "", proxyPort: 1080, theme: "light",
  } }));
  fs.copyFileSync(path.join(f.source, "telegram.session"), path.join(f.destination, "telegram.session"));
  return (...args) => spawnSync("powershell.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", proxyCli,
    "-ProfileRoot", f.destination, ...args], { encoding: "utf8", timeout: 30000 });
}

test("Windows migrated system-proxy repair previews and applies HTTP CONNECT without changing sessions", windows, t => {
  const f = fixture(t), run = proxyFixture(f);
  const session = fs.readFileSync(path.join(f.destination, "telegram.session"));
  let result = run("-SystemProxyAddress", "127.0.0.1:10809");
  assert.ifError(result.error); assert.equal(result.status, 0, result.stderr); assert.match(result.stdout, /PREVIEW/);
  assert.equal(JSON.parse(fs.readFileSync(path.join(f.destination, "network_settings.json"))).proxy.proxy_type, "system");
  result = run("-SystemProxyAddress", "https=127.0.0.1:10809;http=127.0.0.1:10809", "-Apply");
  assert.ifError(result.error); assert.equal(result.status, 0, result.stderr); assert.match(result.stdout, /PROXY REPAIR COMPLETE/);
  const network = JSON.parse(fs.readFileSync(path.join(f.destination, "network_settings.json")));
  const settings = JSON.parse(fs.readFileSync(path.join(f.destination, "settings.json"))).settings;
  assert.deepEqual(network.proxy, { enabled: true, proxy_type: "http", host: "127.0.0.1", port: 10809, username: "" });
  assert.equal(network.vpn.keep, "vpn-setting"); assert.equal(settings.theme, "light");
  assert.equal(settings.proxyType, "http"); assert.equal(settings.proxyHost, "127.0.0.1"); assert.equal(settings.proxyPort, 10809);
  assert.deepEqual(fs.readFileSync(path.join(f.destination, "telegram.session")), session);
  const backups = fs.readdirSync(f.destination).filter(name => name.startsWith("proxy-repair-"));
  assert.equal(backups.length, 1);
  assert.equal(JSON.parse(fs.readFileSync(path.join(f.destination, backups[0], "network_settings.json"))).proxy.proxy_type, "system");
  assert.equal(run("-SystemProxyAddress", "127.0.0.1:10809", "-Apply").status, 0);
  assert.equal(fs.readdirSync(f.destination).filter(name => name.startsWith("proxy-repair-")).length, 1);
});

test("Windows migrated proxy repair retains manual routes and refuses credentials embedded in a proxy URL", windows, t => {
  const f = fixture(t), run = proxyFixture(f);
  let result = run("-SystemProxyAddress", "http://private-fixture-secret@127.0.0.1:10809", "-Apply");
  assert.notEqual(result.status, 0); assert.doesNotMatch(result.stderr + result.stdout, /private-fixture-secret/);
  assert.equal(JSON.parse(fs.readFileSync(path.join(f.destination, "network_settings.json"))).proxy.proxy_type, "system");
  const network = JSON.parse(fs.readFileSync(path.join(f.destination, "network_settings.json")));
  network.proxy.proxy_type = "socks5"; network.proxy.host = "127.0.0.1"; network.proxy.port = 10808;
  fs.writeFileSync(path.join(f.destination, "network_settings.json"), JSON.stringify(network));
  result = run("-SystemProxyAddress", "127.0.0.1:10809", "-Apply");
  assert.notEqual(result.status, 0); assert.match(result.stderr, /manual proxy/i);
  assert.equal(JSON.parse(fs.readFileSync(path.join(f.destination, "network_settings.json"))).proxy.port, 10808);
});

test("Windows migrated proxy repair rolls back its first file when the second replacement is refused", windows, t => {
  const f = fixture(t), run = proxyFixture(f);
  const settingsPath = path.join(f.destination, "settings.json");
  const networkBefore = fs.readFileSync(path.join(f.destination, "network_settings.json"));
  const settingsBefore = fs.readFileSync(settingsPath);
  fs.chmodSync(settingsPath, 0o444);
  try {
    const result = run("-SystemProxyAddress", "127.0.0.1:10809", "-Apply");
    assert.ifError(result.error); assert.notEqual(result.status, 0);
    assert.doesNotMatch(result.stdout, /PROXY REPAIR COMPLETE/);
    assert.deepEqual(fs.readFileSync(path.join(f.destination, "network_settings.json")), networkBefore);
    assert.deepEqual(fs.readFileSync(settingsPath), settingsBefore);
  } finally { fs.chmodSync(settingsPath, 0o666); }
});
