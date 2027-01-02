// Eagerly optimize the late-loaded audit dependency before parallel fixtures
// request it. An old optimizer cache must not turn the audit into a 504.
(async () => {
  const { createServer } = await import('vite');
  const server = await createServer({
    optimizeDeps: { include: ['axe-core'], force: true },
    server: { host: '127.0.0.1', port: 4173, strictPort: true },
  });
  await server.listen();
  server.printUrls();
  for (const signal of ['SIGTERM', 'SIGINT']) process.on(signal, () => void server.close().then(() => process.exit()));
})().catch(error => { console.error('[dev-fixture-server] ' + error.message); process.exitCode = 1; });
