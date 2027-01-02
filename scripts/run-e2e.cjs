// Run the host E2E suites. Android device acceptance is a separate local command.
const { spawnSync } = require('node:child_process');
const path = require('node:path');
const root = path.resolve(__dirname, '..');
const testFfmpeg = process.env.TELEGRAM_DRIVE_TEST_FFMPEG;
const childEnv = testFfmpeg ? { ...process.env, TELEGRAM_DRIVE_TEST_FFMPEG: testFfmpeg } : process.env;
const npm = process.platform === 'win32' ? 'npm.cmd' : 'npm';
const nativeArgs = ['test', '--locked', '--manifest-path', 'app/src-tauri/Cargo.toml', '--features', 'native-e2e', '--test', 'native_e2e'];
const nativeSuite = process.platform === 'linux' && !process.env.DISPLAY
  ? ['xvfb-run', ['-a', 'cargo', ...nativeArgs]]
  : ['cargo', nativeArgs];
const suites = [
  [process.execPath, ['scripts/check-test-policy.cjs']],
  [process.execPath, ['scripts/check-app-security.cjs']],
  [process.execPath, ['scripts/check-ipc-contract.cjs']],
  [process.execPath, ['scripts/check-android-publication.cjs', '--strict']],
  [process.execPath, ['--test', 'scripts/e2e/browser-production.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/npm-audit.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/ipc-contract.e2e.cjs']],
  [process.execPath, ['scripts/e2e/assurance.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/release-authorization.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/multipart-recovery.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/public-downloads.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/publication-history.e2e.cjs', 'scripts/e2e/desktop-packages.e2e.cjs']],
  [process.execPath, ['scripts/e2e/packaged-startup.e2e.cjs']],
  [process.execPath, ['--test', 'scripts/e2e/windows-profile-migration.e2e.cjs']],
  [npm, ['run', 'test:e2e', '--prefix', 'app']],
  ['cargo', ['test', '--locked', '--manifest-path', 'cli/Cargo.toml', '--test', 'cli_e2e']],
  nativeSuite,
];
for (const [command, args] of suites) {
  console.log(`[e2e] ${command} ${args.join(' ')}`);
  const result = spawnSync(command, args, {
    cwd: root,
    stdio: 'inherit',
    env: childEnv,
    // npm.cmd requires cmd.exe; all commands and arguments above are fixed.
    shell: process.platform === 'win32' && command === npm,
  });
  if (result.error) {
    if (command === 'xvfb-run' && result.error.code === 'ENOENT') {
      throw new Error('Native E2E requires a Linux display. Install xvfb and xauth, or provide a working DISPLAY; the suite was not run.');
    }
    throw result.error;
  }
  if (result.status !== 0) process.exit(result.status || 1);
}
console.log('[e2e] All host end-to-end suites passed.');
