const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const root = path.resolve(__dirname, '..');
const app = path.join(root, 'app');
const lock = require(path.join(app, 'package-lock.json'));
const npm = Object.entries(lock.packages).filter(([name, info]) => name.startsWith('node_modules/') && !info.dev)
  .map(([name, info]) => ({ name, version: info.version, directory: path.join(app, name) }));
const cargo = JSON.parse(execFileSync('cargo', [
  'metadata', '--format-version', '1', '--locked', '--filter-platform', 'x86_64-pc-windows-msvc',
  '--manifest-path', path.join(app, 'src-tauri', 'Cargo.toml'),
], { cwd: root, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 }));
const rust = cargo.packages.filter(pkg => pkg.id !== cargo.resolve.root && cargo.resolve.nodes.some(node => node.id === pkg.id))
  .map(pkg => ({ name: pkg.name, version: pkg.version, directory: path.dirname(pkg.manifest_path), licenseFile: pkg.license_file, source: pkg.source }));

function notices(directory) {
  return fs.readdirSync(directory, { withFileTypes: true }).filter(entry => entry.isFile())
    .filter(entry => /^(?:licen[cs]e|copying|notice|copyright)(?:[._-]|$)/i.test(entry.name))
    .map(entry => path.join(directory, entry.name)).sort();
}

const sections = ['Third-party copyright and license notices for Drive for Telegram - Wanqiua.'];
for (const pkg of [...npm, ...rust]) {
  if (!fs.existsSync(pkg.directory)) continue;
  const files = new Set(notices(pkg.directory));
  if (pkg.source?.startsWith('git+')) {
    const checkout = execFileSync('git', ['-C', pkg.directory, 'rev-parse', '--show-toplevel'], { encoding: 'utf8' }).trim();
    for (const file of notices(checkout)) files.add(file);
  }
  if (pkg.licenseFile) files.add(path.resolve(pkg.directory, pkg.licenseFile));
  if (pkg.name === 'node_modules/pdfjs-dist') {
    for (const asset of ['cmaps', 'iccs', 'standard_fonts', 'wasm']) {
      for (const file of notices(path.join(pkg.directory, asset))) files.add(file);
    }
  }
  for (const file of files) {
    sections.push(pkg.name + ' ' + pkg.version + ' / ' + path.relative(pkg.directory, file) + '\n\n' + fs.readFileSync(file, 'utf8').trimEnd());
  }
}
fs.writeFileSync(process.argv[2], sections.join('\n\n' + '-'.repeat(72) + '\n\n') + '\n');
