import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createServer, type ServerResponse } from 'node:http';
import { mkdtempSync, readFileSync, realpathSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture } from './desktop-fixture';

// Real production Dashboard, separate player window, HTTP ranges and Chromium
// decoding. Only the SourceBuffer quota boundary is controlled; this does not
// claim to reproduce the machine's actual native MSE quota.
let movie: Buffer;
test.beforeAll(() => {
  const scratch = mkdtempSync(join(tmpdir(), 'td-mse-recovery-'));
  const resolved = realpathSync(scratch);
  if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-mse-recovery-')) throw new Error('Unsafe media scratch directory');
  const path = join(scratch, 'movie.mp4');
  execFileSync(process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg', [
    '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=320x240:rate=12', '-t', '20',
    '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '1', '-g', '12',
    '-keyint_min', '12', '-sc_threshold', '0', '-pix_fmt', 'yuv420p',
    '-b:v', '800k', '-maxrate', '800k', '-bufsize', '800k',
    '-movflags', '+frag_keyframe+empty_moov+default_base_moof', path,
  ], { windowsHide: true });
  movie = readFileSync(path);
});

type Mode = 'complete' | 'wrong-range' | 'hold-continuation';
async function mediaFixture(page: Page, mode: Mode = 'complete', quota: 'once' | 'always' | 'none' = 'none') {
  const requests: Array<{ range: string; fetch: boolean; start: number; ended: boolean }> = [];
  const held = new Set<ServerResponse>();
  const server = createServer((request, response) => {
    const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? '');
    const start = range ? Number(range[1]) : 0;
    const end = range?.[2] ? Math.min(Number(range[2]), movie.length - 1) : movie.length - 1;
    const fetch = request.headers['sec-fetch-dest'] === 'empty';
    const record = { range: request.headers.range ?? '', fetch, start, ended: false };
    requests.push(record);
    response.setHeader('Access-Control-Allow-Origin', '*');
    response.setHeader('Access-Control-Expose-Headers', 'Content-Range, Content-Length');
    response.setHeader('Accept-Ranges', 'bytes');
    response.setHeader('Content-Type', 'video/mp4');
    if (start >= movie.length) { response.writeHead(416).end(); return; }
    if (mode === 'wrong-range' && fetch && start > 0 && !range?.[2]) {
      response.statusCode = 200;
      response.setHeader('Content-Length', movie.length);
      response.end(movie);
      record.ended = true;
      return;
    }
    if (range) { response.statusCode = 206; response.setHeader('Content-Range', 'bytes ' + start + '-' + end + '/' + movie.length); }
    response.setHeader('Content-Length', end - start + 1);
    if (mode === 'hold-continuation' && fetch && start > 0 && !range?.[2]) {
      response.write(movie.subarray(start, Math.min(start + 32768, end + 1)));
      held.add(response);
      response.once('close', () => { held.delete(response); record.ended = true; });
      return;
    }
    response.end(movie.subarray(start, end + 1));
    record.ended = true;
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const close = async () => { for (const response of held) response.destroy(); server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve())); };
  try {
    const port = (server.address() as { port: number }).port;
    await desktopFixture(page, { streamingPort: port, video: true, transcode: {}, settings: { viewMode: 'grid' }, desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'MSE recovery.mp4', size: movie.length, file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }] });
    await page.context().addInitScript(quota => {
      const state = { mode: quota, attempts: [] as Array<{ id: number; bytes: number; outcome: string }>, failed: null as number | null, buffers: 0 };
      (window as any).__mseBoundary = state;
      const nativeAppend = SourceBuffer.prototype.appendBuffer;
      const ids = new WeakMap<object, number>();
      SourceBuffer.prototype.appendBuffer = function(buffer: BufferSource) {
        let id = ids.get(buffer);
        if (id === undefined) { id = ++state.buffers; ids.set(buffer, id); }
        // The init segment is deliberately left untouched. Later appends use
        // the actual decoded media pipeline and its append queue.
        const reject = buffer.byteLength > 2000 && state.mode !== 'none' && (state.mode === 'always' || state.failed === null);
        if (reject) { state.failed = id; state.attempts.push({ id, bytes: buffer.byteLength, outcome: 'quota' }); throw new DOMException('Controlled MSE quota', 'QuotaExceededError'); }
        state.attempts.push({ id, bytes: buffer.byteLength, outcome: 'append' });
        return nativeAppend.call(this, buffer);
      };
    }, quota);
    await page.unroute('http://localhost:' + port + '/**');
    await page.goto('/');
    const card = page.getByRole('group', { name: 'MSE recovery.mp4', exact: true });
    await card.hover();
    const popupPromise = page.waitForEvent('popup');
    await card.getByRole('button', { name: 'Preview MSE recovery.mp4', exact: true }).click();
    const player = await popupPromise;
    await expect.poll(() => player.locator('video').first().evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(240);
    await player.getByRole('button', { name: 'More playback options', exact: true }).click();
    await player.getByRole('menuitem', { name: 'Compatibility playback', exact: true }).click();
    const dialog = player.getByRole('dialog', { name: 'MSE recovery.mp4', exact: true });
    await expect(dialog).toBeVisible();
    return { player, dialog, requests, held, close: async () => { if (!player.isClosed()) await player.close(); await close(); } };
  } catch (error) { await close(); throw error; }
}

test('the unmodified fragmented source plays through real MSE before quota recovery is exercised', async ({ page }) => {
  const media = await mediaFixture(page);
  try {
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentSrc)).toMatch(/^blob:/);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(240);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1.5);
  } finally { await media.close(); }
});

test('a transient SourceBuffer quota retries the same queued segment before later media', async ({ page }) => {
  const media = await mediaFixture(page, 'complete', 'once');
  try {
    await expect.poll(() => page.evaluate(() => (window as any).__mseBoundary.failed)).not.toBeNull();
    await expect.poll(() => page.evaluate(() => { const state = (window as any).__mseBoundary; return state.attempts.some((attempt: any) => attempt.id === state.failed && attempt.outcome === 'append'); })).toBe(true);
    const order = await page.evaluate(() => { const state = (window as any).__mseBoundary; const failedAt = state.attempts.findIndex((attempt: any) => attempt.outcome === 'quota'); return { failed: state.failed, firstAccepted: state.attempts.slice(failedAt + 1).find((attempt: any) => attempt.outcome === 'append')?.id }; });
    expect(order.firstAccepted).toBe(order.failed);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1.5);
    expect(await media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentSrc)).toMatch(/^blob:/);
    await media.dialog.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect(media.dialog).toHaveCount(0);
  } finally { await media.close(); }
});

test('unrecoverable SourceBuffer quota releases MSE and keeps real native video playable', async ({ page }) => {
  const media = await mediaFixture(page, 'complete', 'always');
  try {
    await expect.poll(() => page.evaluate(() => (window as any).__mseBoundary.failed)).not.toBeNull();
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentSrc), { timeout: 10000 }).toMatch(/^http:/);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1.5);
  } finally { await media.close(); }
});

test('a continuation response that ignores Range never feeds wrong bytes to MSE', async ({ page }) => {
  const media = await mediaFixture(page, 'wrong-range');
  try {
    await expect.poll(() => media.requests.some(request => request.fetch && request.start > 0 && /-$/u.test(request.range))).toBe(true);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentSrc), { timeout: 10000 }).toMatch(/^http:/);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1.5);
  } finally { await media.close(); }
});

test('a media read with no byte progress exits MSE and releases its held HTTP request', async ({ page }) => {
  const media = await mediaFixture(page, 'hold-continuation');
  try {
    await expect.poll(() => media.held.size).toBeGreaterThan(0);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentSrc), { timeout: 20000 }).toMatch(/^http:/);
    await expect.poll(() => media.held.size).toBe(0);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1);
  } finally { await media.close(); }
});
