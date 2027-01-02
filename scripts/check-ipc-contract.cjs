// Static command-name assurance. Payload semantics are covered by typed services and E2Es.
// Uses the repository's existing development TypeScript dependency; ships no runtime package.
const fs = require('node:fs');
const path = require('node:path');
const ts = require('../app/node_modules/typescript');

const rootDefault = path.resolve(__dirname, '..');
let root = rootDefault;
let inventoryOnly = false;
for (let at = 2; at < process.argv.length; at++) {
  if (process.argv[at] === '--root' && process.argv[at + 1]) root = path.resolve(process.argv[++at]);
  else if (process.argv[at] === '--inventory') inventoryOnly = true;
  else throw new Error('Unknown IPC checker argument: ' + process.argv[at]);
}

const normalize = value => value.split(path.sep).join('/');
const profilesDefault = [
  { name: 'windows', os: 'windows', family: 'windows', arch: 'x86_64', env: 'msvc' },
  { name: 'macos', os: 'macos', family: 'unix', arch: 'aarch64', env: '' },
  { name: 'linux', os: 'linux', family: 'unix', arch: 'x86_64', env: 'gnu' },
  { name: 'android', os: 'android', family: 'unix', arch: 'aarch64', env: '' },
  { name: 'ios', os: 'ios', family: 'unix', arch: 'aarch64', env: '' },
];

function tokensFor(source) {
  const tokens = [];
  for (let at = 0; at < source.length;) {
    const start = at;
    if (/\s/.test(source[at])) { at++; continue; }
    if (source.startsWith('//', at)) { const end = source.indexOf('\n', at); at = end < 0 ? source.length : end; continue; }
    if (source.startsWith('/*', at)) {
      let depth = 1;
      at += 2;
      while (at < source.length && depth) {
        if (source.startsWith('/*', at)) { depth++; at += 2; }
        else if (source.startsWith('*/', at)) { depth--; at += 2; }
        else at++;
      }
      if (depth) throw new Error('Unterminated Rust comment');
      continue;
    }
    const raw = source.slice(at).match(/^(?:br|r)(#*)"/);
    if (raw) {
      const end = source.indexOf('"' + raw[1], at + raw[0].length);
      if (end < 0) throw new Error('Unterminated Rust raw string');
      tokens.push({ text: source.slice(at, end + raw[1].length + 1), kind: 'string' });
      at = end + raw[1].length + 1;
      continue;
    }
    const character = source.slice(at).match(/^'(?:\\(?:u\{[0-9A-Fa-f_]+\}|x[0-9A-Fa-f]{2}|[^\r\n])|[^'\\\r\n])'/u);
    if (character) {
      tokens.push({ text: character[0], kind: 'character' });
      at += character[0].length;
      continue;
    }
    if (source[at] === '"') {
      at++;
      while (at < source.length && source[at] !== '"') { if (source[at] === '\\') at++; at++; }
      if (at === source.length) throw new Error('Unterminated Rust string');
      at++;
      tokens.push({ text: source.slice(start, at), kind: 'string' });
      continue;
    }
    if (/[A-Za-z_]/.test(source[at])) {
      at++;
      while (at < source.length && /[A-Za-z0-9_]/.test(source[at])) at++;
      tokens.push({ text: source.slice(start, at), kind: 'identifier' });
    } else tokens.push({ text: source[at++], kind: 'symbol' });
  }
  const pairs = new Map();
  const stack = [];
  const close = { ')': '(', ']': '[', '}': '{' };
  tokens.forEach((token, at) => {
    if (['(', '[', '{'].includes(token.text)) stack.push(at);
    else if (close[token.text]) {
      const opening = stack.pop();
      if (opening === undefined || tokens[opening].text !== close[token.text]) throw new Error('Unbalanced Rust delimiters');
      pairs.set(opening, at);
    }
  });
  if (stack.length) throw new Error('Unbalanced Rust delimiters');
  return { tokens, pairs };
}

function cfgExpression(tokens) {
  let at = 0;
  const parse = () => {
    const name = tokens[at++]?.text;
    if (!name) throw new Error('Empty cfg expression');
    if (tokens[at]?.text === '(') {
      at++;
      const values = [];
      while (tokens[at]?.text !== ')') {
        values.push(parse());
        if (tokens[at]?.text === ',') at++;
        else if (tokens[at]?.text !== ')') throw new Error('Invalid cfg list');
      }
      at++;
      if (!['all', 'any', 'not'].includes(name) || (name === 'not' && values.length !== 1)) throw new Error('Unsupported cfg operator: ' + name);
      return { operator: name, values };
    }
    if (tokens[at]?.text === '=') {
      at++;
      const text = tokens[at++]?.text;
      if (!text || !text.startsWith('"')) throw new Error('Invalid cfg value');
      return { name, value: JSON.parse(text) };
    }
    return { name };
  };
  const result = parse();
  if (at !== tokens.length) throw new Error('Unexpected cfg tokens');
  return result;
}

function evaluateCfg(cfg, profile) {
  if (cfg.operator === 'all') return cfg.values.map(value => evaluateCfg(value, profile)).every(Boolean);
  if (cfg.operator === 'any') return cfg.values.map(value => evaluateCfg(value, profile)).some(Boolean);
  if (cfg.operator === 'not') return !evaluateCfg(cfg.values[0], profile);
  const mobile = ['android', 'ios'].includes(profile.os);
  const atoms = { desktop: !mobile, mobile, windows: profile.os === 'windows', unix: profile.family === 'unix', debug_assertions: false, test: false };
  if (cfg.value === undefined && Object.hasOwn(atoms, cfg.name)) return atoms[cfg.name];
  const fields = { target_os: 'os', target_family: 'family', target_arch: 'arch', target_env: 'env' };
  if (Object.hasOwn(fields, cfg.name)) return profile[fields[cfg.name]] === cfg.value;
  if (cfg.name === 'feature') return (profile.features || []).includes(cfg.value);
  throw new Error('Unsupported cfg atom: ' + cfg.name);
}

function attributeConditions(tokens, pairs, at) {
  const end = pairs.get(at + 1);
  if (end === undefined) throw new Error('Invalid Rust attribute');
  const attribute = tokens.slice(at + 2, end);
  if (attribute[0]?.text === 'cfg') {
    if (attribute[1]?.text !== '(' || attribute.at(-1)?.text !== ')') throw new Error('Invalid cfg attribute');
    return { end, conditions: [cfgExpression(attribute.slice(2, -1))] };
  }
  if (attribute[0]?.text === 'cfg_attr') {
    if (attribute[1]?.text !== '(' || attribute.at(-1)?.text !== ')') throw new Error('Invalid cfg_attr attribute');
    const body = attribute.slice(2, -1);
    let depth = 0;
    let separator = -1;
    for (let index = 0; index < body.length; index++) {
      if (body[index].text === '(') depth++;
      if (body[index].text === ')') depth--;
      if (!depth && body[index].text === ',') { separator = index; break; }
    }
    if (separator < 0) throw new Error('Invalid cfg_attr condition');
    const gate = cfgExpression(body.slice(0, separator));
    const nested = body.slice(separator + 1);
    if (nested[0]?.text !== 'cfg') return { end, conditions: [] };
    if (nested[1]?.text !== '(' || nested.at(-1)?.text !== ')') throw new Error('Unsupported cfg_attr registration');
    return { end, conditions: [{ operator: 'any', values: [{ operator: 'not', values: [gate] }, cfgExpression(nested.slice(2, -1))] }] };
  }
  return { end, conditions: [] };
}

function registrationsFor(source, file) {
  const { tokens, pairs } = tokensFor(source);
  const records = [];
  let macros = 0;
  const walk = (from, to, inherited) => {
    let pending = [];
    for (let at = from; at < to; at++) {
      if (tokens[at].text === '#' && tokens[at + 1]?.text === '[') {
        const attribute = attributeConditions(tokens, pairs, at);
        pending.push(...attribute.conditions);
        at = attribute.end;
      } else if (tokens[at].text === 'generate_handler' && tokens[at + 1]?.text === '!') {
        const opening = at + 2;
        const end = pairs.get(opening);
        if (tokens[opening]?.text !== '[' || end === undefined) throw new Error('Unsupported generate_handler syntax in ' + file);
        const macro = ++macros;
        let conditions = [];
        for (let entry = opening + 1; entry < end;) {
          if (tokens[entry].text === '#' && tokens[entry + 1]?.text === '[') {
            const attribute = attributeConditions(tokens, pairs, entry);
            conditions.push(...attribute.conditions);
            entry = attribute.end + 1;
            continue;
          }
          if (tokens[entry].text === ',') { entry++; continue; }
          const start = entry;
          while (entry < end && tokens[entry].text !== ',') entry++;
          const commandPath = tokens.slice(start, entry).map(token => token.text).join('');
          if (!/^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*$/.test(commandPath)) throw new Error('Unsupported handler entry: ' + commandPath);
          records.push({ command: commandPath.split('::').at(-1), conditions: [...inherited, ...pending, ...conditions], file, macro });
          conditions = [];
        }
        pending = [];
        at = end;
      } else if (pairs.has(at)) {
        const end = pairs.get(at);
        walk(at + 1, end, [...inherited, ...pending]);
        if (tokens[at].text === '{') pending = [];
        at = end;
      } else if (tokens[at].text === ';') pending = [];
    }
  };
  walk(0, tokens.length, []);
  return { records, macros };
}

function filesFor(relative) {
  const absolute = path.resolve(root, relative);
  if (!absolute.startsWith(root + path.sep)) throw new Error('IPC source must be inside the repository: ' + relative);
  const stat = fs.statSync(absolute);
  if (stat.isFile()) return [absolute];
  if (!stat.isDirectory()) throw new Error('Invalid IPC source: ' + relative);
  return fs.readdirSync(absolute, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name)).flatMap(entry =>
    entry.isDirectory() ? filesFor(normalize(path.relative(root, path.join(absolute, entry.name)))) : /\.(?:ts|tsx)$/.test(entry.name) ? [path.join(absolute, entry.name)] : []);
}

try {
  const policy = JSON.parse(fs.readFileSync(path.join(root, 'dependency-policy/ipc-contract.json'), 'utf8'));
  if (policy.schemaVersion !== 1 || !Array.isArray(policy.sources) || !policy.sources.length || !Array.isArray(policy.registries) || !policy.registries.length) throw new Error('Invalid IPC contract policy');
  const profiles = policy.profiles || profilesDefault;
  const errors = [];
  const allRecords = [];
  let macros = 0;
  for (const registry of policy.registries) {
    const parsed = registrationsFor(fs.readFileSync(path.resolve(root, registry), 'utf8'), registry);
    allRecords.push(...parsed.records);
    macros += parsed.macros;
  }
  if (!macros) throw new Error('No generate_handler registrations were found');
  const registrations = new Map();
  for (const profile of profiles) {
    const active = new Map();
    for (const record of allRecords) {
      // Evaluate every condition to refuse unknown cfg syntax even in an inactive branch.
      const enabled = record.conditions.map(condition => evaluateCfg(condition, profile)).every(Boolean);
      if (!enabled) continue;
      const occurrences = active.get(record.command) || [];
      occurrences.push(record);
      active.set(record.command, occurrences);
    }
    for (const [command, occurrences] of active) if (occurrences.length > 1) errors.push('Duplicate registration for ' + command + ' on ' + profile.name + ' (' + occurrences.length + ' entries)');
    registrations.set(profile.name, active);
  }

  for (const command of policy.requiredWindowsCommands || []) {
    if (!registrations.get('windows').has(command)) {
      errors.push('Missing Windows feature registration for ' + command);
    }
  }

  const sourceTargets = new Map();
  for (const source of policy.sources) for (const file of filesFor(source.path)) {
    const targets = sourceTargets.get(file) || new Set();
    for (const target of source.targets || ['windows', 'macos', 'linux']) {
      if (!registrations.has(target)) throw new Error('Unknown IPC target: ' + target);
      targets.add(target);
    }
    sourceTargets.set(file, targets);
  }
  const program = ts.createProgram([...sourceTargets.keys()], { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext, moduleResolution: ts.ModuleResolutionKind.Bundler, jsx: ts.JsxEmit.ReactJSX, noEmit: true, skipLibCheck: true });
  const checker = program.getTypeChecker();
  const staticCalls = new Map();
  const finiteDynamic = [];
  const finiteValues = expression => {
    const type = checker.getTypeAtLocation(expression);
    const values = type.isUnion() ? type.types : [type];
    if (!values.length || values.some(value => !(value.flags & ts.TypeFlags.StringLiteral))) throw new Error('Dynamic IPC command must have a finite string-literal type: ' + expression.getText());
    return [...new Set(values.map(value => value.value))].sort();
  };
  for (const [file, targets] of sourceTargets) {
    const source = program.getSourceFile(file);
    if (!source) throw new Error('TypeScript could not read IPC source: ' + file);
    const aliases = new Set(['invoke']);
    for (const statement of source.statements) if (ts.isImportDeclaration(statement) && statement.moduleSpecifier.text === '@tauri-apps/api/core') {
      const bindings = statement.importClause?.namedBindings;
      if (bindings && ts.isNamedImports(bindings)) for (const element of bindings.elements) if ((element.propertyName || element.name).text === 'invoke') aliases.add(element.name.text);
    }
    const visit = node => {
      if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && aliases.has(node.expression.text)) {
        const expression = node.arguments[0];
        if (!expression) throw new Error('IPC invocation without a command in ' + normalize(path.relative(root, file)));
        let commands;
        let staticCommand = false;
        if (ts.isStringLiteral(expression) || ts.isNoSubstitutionTemplateLiteral(expression)) { commands = [expression.text]; staticCommand = true; }
        else if (ts.isTemplateExpression(expression)) {
          commands = [expression.head.text];
          for (const span of expression.templateSpans) {
            commands = commands.flatMap(prefix => finiteValues(span.expression).map(value => prefix + value + span.literal.text));
            if (commands.length > 128) throw new Error('Finite IPC expansion exceeds 128 commands');
          }
        } else commands = finiteValues(expression);
        if (!commands.every(command => command.startsWith('plugin:'))) {
          if (staticCommand) {
            const seen = staticCalls.get(commands[0]) || new Set();
            for (const target of targets) seen.add(target);
            staticCalls.set(commands[0], seen);
          } else finiteDynamic.push({ source: normalize(path.relative(root, file)), template: expression.getText(), commands: [...new Set(commands)].sort() });
          for (const command of commands) for (const target of targets) if (!registrations.get(target).has(command)) errors.push('Missing registration for ' + command + ' on ' + target + ' (' + normalize(path.relative(root, file)) + ')');
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
  }
  const staticCommands = [...staticCalls.keys()].sort();
  finiteDynamic.sort((a, b) => (a.source + a.template).localeCompare(b.source + b.template));
  if (!inventoryOnly) {
    if (JSON.stringify(staticCommands) !== JSON.stringify([...(policy.staticCommands || [])].sort())) errors.push('Static IPC inventory changed; review the explicit command registry');
    const expectedDynamic = [...(policy.finiteDynamic || [])].sort((a, b) => (a.source + a.template).localeCompare(b.source + b.template));
    if (JSON.stringify(finiteDynamic) !== JSON.stringify(expectedDynamic)) errors.push('Finite dynamic IPC inventory changed; review the explicit template registry');
  }
  const legacy = policy.compatibilityCommands || [];
  for (const command of legacy) {
    if (staticCalls.has(command) || finiteDynamic.some(entry => entry.commands.includes(command))) errors.push('Compatibility-only command has an active scoped client: ' + command);
    for (const target of policy.compatibilityTargets || ['windows', 'macos', 'linux']) if (!registrations.get(target)?.has(command)) errors.push('Missing compatibility registration for ' + command + ' on ' + target);
  }
  if (errors.length) throw new Error([...new Set(errors)].join('\n'));
  const result = { status: 'PASS', sourceFiles: sourceTargets.size, handlerMacros: macros, registrationEntries: allRecords.length, cfgConditions: new Set(allRecords.flatMap(record => record.conditions.map(condition => JSON.stringify(condition)))).size, checkedPlatforms: profiles.map(profile => profile.name), staticCommands, finiteDynamic, compatibilityCommands: legacy };
  console.log(JSON.stringify(result, null, 2));
} catch (error) {
  console.error('[ipc-contract] ' + error.message);
  process.exitCode = 1;
}
