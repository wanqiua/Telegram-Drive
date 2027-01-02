const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { defaultAppRoot, prepareBuild, verifyBuild, selectedProjects } = require('./e2e-build-provenance.cjs');

try {
  const args = process.argv.slice(2);
  if (args.length === 1 && args[0] === '--prepare') {
    prepareBuild();
  } else {
    const prepared = args.includes('--prepared');
    const playwrightArgs = args.filter(arg => arg !== '--prepared');
    const collecting = playwrightArgs.some(arg => ['--list', '--help', '-h'].includes(arg));
    if (!collecting && selectedProjects(playwrightArgs).includes('production-journeys')) {
      if (prepared) verifyBuild(); else prepareBuild();
    }
    const result = spawnSync(process.execPath, [path.join(defaultAppRoot, 'node_modules', '@playwright', 'test', 'cli.js'), 'test', ...playwrightArgs], {
      cwd: defaultAppRoot, stdio: 'inherit', env: process.env,
    });
    if (result.error) throw result.error;
    process.exitCode = result.status || (result.signal ? 1 : 0);
  }
} catch (error) {
  console.error('[browser-e2e] ' + error.message);
  process.exitCode = 1;
}
