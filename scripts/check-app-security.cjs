// Validate actual application configuration without a unit-test framework.
const fs = require('node:fs');
const path = require('node:path');
const root = path.resolve(__dirname, '..', 'app');
// These files are part of the release input, including the untracked Cargo
// configuration that enables FTS5 and the build-time SQLite capability probe.
for (const file of ['.cargo/config.toml', 'app/src-tauri/Cargo.toml', 'app/src-tauri/Cargo.lock', 'app/src-tauri/build.rs', 'app/src-tauri/build/search-support.rs']) {
  if (!fs.statSync(path.resolve(root, '..', file)).isFile()) throw new Error(`Missing release build input: ${file}`);
}
const json = file => JSON.parse(fs.readFileSync(path.join(root, file), 'utf8'));
const config = json('src-tauri/tauri.conf.json');
if (config.plugins?.updater) throw new Error('Application update endpoints must remain disabled.');
if (config.plugins?.shell?.open !== '(?:https?://[^\\s]+|mailto:[^\\s]+)') throw new Error('Shell URL scope must allow only HTTP, HTTPS and mailto.');
const csp = config.app?.security?.csp;
if (typeof csp !== 'string') throw new Error('A production WebView CSP is required.');
const directives = new Map(csp.split(';').map(value => value.trim()).filter(Boolean).map(value => {
  const [name, ...sources] = value.split(/\s+/);
  return [name, sources];
}));
const scripts = directives.get('script-src') || [];
if (!scripts.includes("'self'") || scripts.some(value => ["'unsafe-inline'", "'unsafe-eval'", '*'].includes(value))) {
  throw new Error('WebView scripts must be self-hosted without inline/eval/wildcard execution.');
}
for (const [name, expected] of [['object-src', "'none'"], ['base-uri', "'self'"], ['form-action', "'self'"]]) {
  const sources = directives.get(name);
  if (sources?.length !== 1 || sources[0] !== expected) throw new Error(`Invalid ${name} restriction.`);
}
const mobile = json('src-tauri/capabilities/mobile.json');
const desktop = json('src-tauri/capabilities/default.json');
if (mobile.platforms?.length !== 1 || mobile.platforms[0] !== 'android') {
  throw new Error('Mobile capabilities must remain restricted to Android.');
}
if (desktop.platforms?.length !== 3 || !['linux', 'macOS', 'windows'].every(value => desktop.platforms.includes(value))) {
  throw new Error('Desktop capabilities must remain restricted to desktop platforms.');
}
if (![mobile.identifier, desktop.identifier].every(value => config.app.security.capabilities.includes(value))) {
  throw new Error('The application must declare its platform-specific capabilities.');
}
for (const capability of [mobile, desktop]) {
  const opener = capability.permissions.find(value => value?.identifier === 'opener:allow-open-url');
  const schemes = (opener?.allow || []).map(value => value.url).sort();
  if (JSON.stringify(schemes) !== JSON.stringify(['http://*', 'https://*', 'mailto:*'])
      || capability.permissions.some(value => ['opener:default', 'opener:allow-default-urls', 'opener:allow-open-path'].includes(value))) {
    throw new Error('Opener URLs must have explicit HTTP/HTTPS/mailto scopes without generic path permission.');
  }
}
if (!desktop.permissions.includes('opener:allow-reveal-item-in-dir')) throw new Error('Download reveal permission is required.');
// Updates are fetched over HTTPS only, and verified with the configured public key.
// The published REST contract and the registered routes describe the same API.
function rustSourceViews(source) {
  let attributes = '';
  let code = '';
  const masked = value => value.replace(/[^\r\n]/g, ' ');
  for (let index = 0; index < source.length;) {
    let end = index + 1;
    if (source.startsWith('//', index)) {
      const newline = source.indexOf('\n', index + 2);
      end = newline < 0 ? source.length : newline;
      const comment = masked(source.slice(index, end));
      attributes += comment;
      code += comment;
    } else if (source.startsWith('/*', index)) {
      let depth = 1;
      end = index + 2;
      while (end < source.length && depth) {
        if (source.startsWith('/*', end)) { depth++; end += 2; }
        else if (source.startsWith('*/', end)) { depth--; end += 2; }
        else end++;
      }
      if (depth) throw new Error('Unclosed Rust comment in REST source.');
      const comment = masked(source.slice(index, end));
      attributes += comment;
      code += comment;
    } else {
      const raw = /^(?:br|r)(#*)"/.exec(source.slice(index));
      const character = /^'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\r\n])'/.exec(source.slice(index));
      let literal = false;
      if (raw) {
        const closing = source.indexOf('"' + raw[1], index + raw[0].length);
        if (closing < 0) throw new Error('Unclosed Rust raw string in REST source.');
        end = closing + 1 + raw[1].length;
        literal = true;
      } else if (source[index] === '"') {
        for (; end < source.length; end++) {
          if (source[end] === '\\') end++;
          else if (source[end] === '"') { end++; break; }
        }
        literal = true;
      } else if (character) {
        end = index + character[0].length;
        literal = true;
      }
      const value = source.slice(index, end);
      attributes += value;
      code += literal ? masked(value) : value;
    }
    index = end;
  }
  return { attributes, code };
}

const entry = path.join(root, 'src-tauri/src/api_routes.rs');
const directory = path.join(root, 'src-tauri/src/api_routes');
function routeSources(directory) {
  return fs.readdirSync(directory, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))
    .flatMap(item => {
      const file = path.join(directory, item.name);
      return item.isDirectory() ? routeSources(file) : item.isFile() && item.name.endsWith('.rs') ? [file] : [];
    });
}
const sources = new Map([entry, ...routeSources(directory)].map(file => [
  file, rustSourceViews(fs.readFileSync(file, 'utf8')),
]));
const reached = new Set();
const pending = [entry];
while (pending.length) {
  const file = pending.pop();
  if (reached.has(file)) continue;
  reached.add(file);
  const base = path.basename(file) === 'mod.rs' ? path.dirname(file) : file.slice(0, -3);
  for (const [, name] of sources.get(file).code.matchAll(/\bmod\s+([A-Za-z_]\w*)\s*;/g)) {
    const candidates = [path.join(base, name + '.rs'), path.join(base, name, 'mod.rs')]
      .filter(candidate => sources.has(candidate));
    if (candidates.length !== 1) throw new Error('Missing or ambiguous REST module: ' + name);
    pending.push(candidates[0]);
  }
}
const drift = [...sources.keys()].filter(file => !reached.has(file))
  .map(file => 'unlinked route module: ' + path.relative(directory, file));
const routes = new Map();
const handlers = new Map();
const registrations = [];
const functions = new Map();
for (const [file, source] of sources) {
  const definitions = [...source.attributes.matchAll(/#\[\s*(get|post|patch|put|delete|head|options)\s*\(\s*"([^"]+)"[^\]]*\]\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_]\w*)/g)];
  const attributes = [...source.attributes.matchAll(/#\[\s*(?:get|post|patch|put|delete|head|options)\s*\(/g)];
  if (attributes.length !== definitions.length) drift.push('unrecognized route definition: ' + file);
  for (const [, method, route, handler] of definitions) {
    const key = method + ' ' + route;
    if (routes.has(key)) drift.push('duplicate route: ' + key);
    if (handlers.has(handler)) drift.push('duplicate route handler: ' + handler);
    routes.set(key, handler);
    handlers.set(handler, key);
  }
  for (const match of source.code.matchAll(/\bfn\s+([A-Za-z_]\w*)[^;{]*\{/g)) {
    const start = match.index + match[0].length;
    let end = start;
    let depth = 1;
    while (end < source.code.length && depth) {
      if (source.code[end] === '{') depth++;
      else if (source.code[end] === '}') depth--;
      end++;
    }
    if (depth) drift.push('unclosed configuration function: ' + file);
    const bodies = functions.get(match[1]) || [];
    bodies.push({ file, body: source.code.slice(start, end - 1) });
    functions.set(match[1], bodies);
  }
}
// Only configure_api and helpers it actually configures install handlers. A
// service call in a dead helper cannot make a missing live route look present.
function configuredServices(name, stack = []) {
  if (stack.includes(name)) {
    drift.push('recursive REST configuration: ' + name);
    return;
  }
  const bodies = functions.get(name) || [];
  if (bodies.length !== 1) {
    drift.push('missing or ambiguous configuration function: ' + name);
    return;
  }
  const { file, body } = bodies[0];
  const services = [...body.matchAll(/\.service\s*\(\s*([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*\)/g)];
  if (services.length !== [...body.matchAll(/\.service\s*\(/g)].length) {
    drift.push('unrecognized service registration: ' + file);
  }
  registrations.push(...services.map(([, handler]) => handler.split('::').at(-1)));
  const helpers = [...body.matchAll(/\.configure\s*\(\s*([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*\)/g)];
  if (helpers.length !== [...body.matchAll(/\.configure\s*\(/g)].length) {
    drift.push('unrecognized REST configuration: ' + file);
  }
  for (const [, helper] of helpers) configuredServices(helper.split('::').at(-1), [...stack, name]);
}
configuredServices('configure_api');
const counts = new Map();
for (const handler of registrations) {
  counts.set(handler, (counts.get(handler) || 0) + 1);
  if (!handlers.has(handler)) drift.push('unknown registration: ' + handler);
}
for (const handler of handlers.keys()) {
  if (!counts.has(handler)) drift.push('not registered: ' + handler);
  else if (counts.get(handler) !== 1) drift.push('duplicate registration: ' + handler);
}
const contract = new Set(Object.entries(json('src-tauri/api/openapi-v1.json').paths)
  .flatMap(([route, operations]) => Object.keys(operations).map(method => method + ' ' + route)));
drift.push(...[...routes.keys()].filter(value => !contract.has(value)).map(value => 'undocumented: ' + value),
  ...[...contract].filter(value => !routes.has(value)).map(value => 'not implemented: ' + value));
if (!routes.size || drift.length) throw new Error('REST contract differs from the routes: ' + (drift.join('; ') || 'no routes found'));
console.log('[app-security] WebView CSP, capability and REST module/registration/contract configuration passed.');
