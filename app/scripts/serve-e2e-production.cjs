// Dedicated loopback server for the exact verified production build.
const fs = require('node:fs/promises');
const path = require('node:path');
const { createServer } = require('node:http');
const { defaultAppRoot, verifyBuild } = require('./e2e-build-provenance.cjs');

try {
  let appRoot = defaultAppRoot;
  let port = 4174;
  const args = process.argv.slice(2);
  for (let index = 0; index < args.length; index++) {
    if (args[index] === '--app-root' && args[index + 1]) appRoot = path.resolve(args[++index]);
    else if (args[index] === '--port' && args[index + 1]) port = Number(args[++index]);
    else throw new Error('Unknown production-server argument: ' + args[index]);
  }
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('Invalid production-server port.');
  const proof = verifyBuild(appRoot);
  const distRoot = path.join(appRoot, 'dist');
  const contentTypes = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.wasm': 'application/wasm' };
  const server = createServer(async (request, response) => {
    response.setHeader('Cache-Control', 'no-store');
    response.setHeader('X-Content-Type-Options', 'nosniff');
    if (!['GET', 'HEAD'].includes(request.method)) { response.writeHead(405).end(); return; }
    try {
      const pathname = decodeURIComponent(new URL(request.url, 'http://127.0.0.1').pathname);
      if (pathname === '/_e2e/production-ready') {
        response.setHeader('Content-Type', 'text/plain');
        response.end(request.method === 'HEAD' ? undefined : proof.artifactHash);
        return;
      }
      if (['/src/', '/@vite/', '/@react-refresh', '/node_modules/', '/.vite/'].some(prefix => pathname.startsWith(prefix))) {
        response.writeHead(404).end(); return;
      }
      const relative = pathname === '/' ? 'index.html' : pathname.slice(1);
      const file = path.resolve(distRoot, relative);
      if (!file.startsWith(distRoot + path.sep)) { response.writeHead(403).end(); return; }
      const body = await fs.readFile(file);
      response.setHeader('Content-Type', contentTypes[path.extname(file)] || 'application/octet-stream');
      response.end(request.method === 'HEAD' ? undefined : body);
    } catch { response.writeHead(404).end(); }
  });
  server.on('error', error => { console.error('[production-e2e-server] ' + error.message); process.exitCode = 1; });
  server.listen(port, '127.0.0.1', () => {
    console.log('[production-e2e-server] http://127.0.0.1:' + server.address().port + ' ' + proof.artifactHash);
  });
  for (const signal of ['SIGTERM', 'SIGINT']) process.on(signal, () => server.close(() => process.exit()));
} catch (error) {
  console.error('[production-e2e-server] ' + error.message);
  process.exitCode = 1;
}
