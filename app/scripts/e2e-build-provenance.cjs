// Test tooling only: the proof stays in node_modules, never in the shipped dist.
const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { spawnSync } = require('node:child_process');

const defaultAppRoot = path.resolve(__dirname, '..');
const projects = ['production-journeys', 'dev-fixture'];

function filesUnder(root, relative) {
  const absolute = path.join(root, relative);
  if (!fs.existsSync(absolute)) return [];
  const stat = fs.lstatSync(absolute);
  if (stat.isSymbolicLink()) throw new Error('Build provenance refuses symbolic links: ' + relative);
  if (stat.isFile()) return [relative];
  if (!stat.isDirectory()) throw new Error('Unsupported build input: ' + relative);
  return fs.readdirSync(absolute).sort().flatMap(name => filesUnder(root, path.join(relative, name)));
}

function digestFiles(root, files) {
  const hash = createHash('sha256');
  for (const relative of [...files].sort()) {
    hash.update(relative.split(path.sep).join('/'));
    hash.update(String.fromCharCode(0));
    hash.update(fs.readFileSync(path.join(root, relative)));
    hash.update(String.fromCharCode(0));
  }
  return hash.digest('hex');
}

function sourceDigest(appRoot = defaultAppRoot) {
  const required = ['package.json', 'package-lock.json', 'index.html', 'vite.config.ts', 'tsconfig.json'];
  for (const file of required) {
    if (!fs.existsSync(path.join(appRoot, file))) throw new Error('Missing build input: ' + file);
  }
  const inputs = [...required, 'tsconfig.node.json', 'postcss.config.js', 'bundle-budget.json', 'src', 'public', 'scripts'];
  const filesHash = digestFiles(appRoot, inputs.flatMap(input => filesUnder(appRoot, input)));
  const distribution = [process.env.VITE_WINDOWS_FORK, process.env.VITE_FORK_REVISION,
    process.env.VITE_FORK_COMMIT, process.env.TELEGRAM_DRIVE_MOBILE];
  return createHash('sha256').update(filesHash).update(JSON.stringify(distribution)).digest('hex');
}

function artifactDigest(appRoot = defaultAppRoot) {
  const distRoot = path.join(appRoot, 'dist');
  if (!fs.existsSync(path.join(distRoot, 'index.html')) || !fs.existsSync(path.join(distRoot, '.vite', 'manifest.json'))) {
    throw new Error('Production E2E requires dist/index.html and dist/.vite/manifest.json. Run npm run test:e2e:prepare.');
  }
  const manifest = JSON.parse(fs.readFileSync(path.join(distRoot, '.vite', 'manifest.json'), 'utf8'));
  if (!manifest['index.html']?.isEntry || !fs.existsSync(path.join(distRoot, manifest['index.html'].file))) {
    throw new Error('Production E2E requires the compiled index entry in the Vite manifest.');
  }
  if (JSON.stringify(manifest).includes('/components/dev/')) {
    throw new Error('Production E2E refuses development fixture entries in the build manifest.');
  }
  return digestFiles(distRoot, filesUnder(distRoot, '.'));
}

function proofPath(appRoot) {
  return path.join(appRoot, 'node_modules', '.cache', 'telegram-drive', 'e2e-production-build.json');
}

function prepareBuild(appRoot = defaultAppRoot) {
  const proof = proofPath(appRoot);
  if (fs.existsSync(proof)) fs.unlinkSync(proof);
  const sourceHash = sourceDigest(appRoot);
  const npmCli = process.env.npm_execpath;
  const command = npmCli ? process.execPath : process.platform === 'win32' ? 'npm.cmd' : 'npm';
  const args = npmCli ? [npmCli, 'run', 'build:verify'] : ['run', 'build:verify'];
  const result = spawnSync(command, args, {
    cwd: appRoot, stdio: 'inherit', env: process.env,
    shell: process.platform === 'win32' && command === 'npm.cmd',
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error('Production E2E build:verify failed with exit code ' + result.status);
  if (sourceDigest(appRoot) !== sourceHash) throw new Error('Build inputs changed while preparing production E2E. Build again after editing finishes.');
  const record = {
    format: 'telegram-drive-e2e-build-v1',
    sourceHash, artifactHash: artifactDigest(appRoot),
    builtAt: new Date().toISOString(), nodeVersion: process.version,
  };
  fs.mkdirSync(path.dirname(proof), { recursive: true });
  fs.writeFileSync(proof, JSON.stringify(record, null, 2) + String.fromCharCode(10));
  console.log('[browser-e2e] Prepared current production artifacts: ' + record.artifactHash);
  return record;
}

function verifyBuild(appRoot = defaultAppRoot) {
  const artifactHash = artifactDigest(appRoot);
  const proof = proofPath(appRoot);
  if (!fs.existsSync(proof)) throw new Error('Production E2E has no verified current build. Run npm run test:e2e:prepare.');
  const record = JSON.parse(fs.readFileSync(proof, 'utf8'));
  if (record.format !== 'telegram-drive-e2e-build-v1' || record.sourceHash !== sourceDigest(appRoot)) {
    throw new Error('Production E2E build is stale: source, configuration or lockfile changed. Run npm run test:e2e:prepare.');
  }
  if (record.artifactHash !== artifactHash) throw new Error('Production E2E artifacts changed after build verification. Run npm run test:e2e:prepare.');
  return record;
}

function selectedProjects(args = process.argv.slice(2)) {
  const requested = [];
  for (let index = 0; index < args.length; index++) {
    if (args[index].startsWith('--project=')) requested.push(args[index].slice('--project='.length));
    if (args[index] === '--project') {
      while (args[index + 1] && !args[index + 1].startsWith('-')) requested.push(args[++index]);
    }
  }
  if (!requested.length) return projects;
  return projects.filter(project => requested.some(pattern => {
    if (pattern === '*') return true;
    if (!pattern.includes('*')) return pattern === project;
    const parts = pattern.split('*');
    let offset = 0;
    if (!project.startsWith(parts[0])) return false;
    for (const part of parts) {
      const next = project.indexOf(part, offset);
      if (next < 0) return false;
      offset = next + part.length;
    }
    return project.endsWith(parts.at(-1));
  }));
}

module.exports = { defaultAppRoot, prepareBuild, verifyBuild, selectedProjects };
