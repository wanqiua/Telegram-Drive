import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createServer, type ServerResponse } from 'node:http';
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Production Dashboard -> separate player -> real HTTP Range bytes/Chromium decoding.
// Telegram/IPC is controlled. Two explicit DOM events exercise the media-event UI
// boundary; the stalled-body journeys below use actual withheld HTTP bytes.
let movie: Buffer;
let initialBytes: number;
test.beforeAll(() => {
  const scratch = mkdtempSync(join(tmpdir(), 'td-buffering-e2e-'));
  try {
    const filename = join(scratch, 'movie.mp4');
    const ffmpeg = process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg';
    const ffprobe = ffmpeg === 'ffmpeg' ? 'ffprobe' : join(dirname(ffmpeg), process.platform === 'win32' ? 'ffprobe.exe' : 'ffprobe');
    execFileSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=12', '-t', '20', '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '1', '-g', '12', '-keyint_min', '12', '-sc_threshold', '0', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', filename], { windowsHide: true });
    movie = readFileSync(filename);
    const packets = JSON.parse(execFileSync(ffprobe, ['-v', 'error', '-select_streams', 'v:0', '-show_packets', '-show_entries', 'packet=pts_time,pos,size', '-of', 'json', filename], { windowsHide: true, encoding: 'utf8', maxBuffer: 4 * 1024 * 1024 })).packets as { pts_time: string; pos: string; size: string }[];
    initialBytes = Math.max(...packets.filter(packet => Number(packet.pts_time) <= 2.5).map(packet => Number(packet.pos) + Number(packet.size)));
    if (!(initialBytes > 0 && initialBytes < movie.length)) throw new Error('Invalid initial video prefix');
  } finally {
    const resolved = realpathSync(scratch);
    if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-buffering-e2e-')) throw new Error('Unsafe buffering fixture directory');
    rmSync(resolved, { recursive: true, force: true });
  }
});

interface RequestObservation { start: number; end: number; bytesSent: number; finished: boolean }
async function fixture(page: Page, hold = false, noInitialMetadata = false) {
  let held = hold;
  let denyNewMetadata = noInitialMetadata;
  const requests: RequestObservation[] = [];
  const pending = new Map<ServerResponse, { observation: RequestObservation; cursor: number }>();
  const server = createServer((request, response) => {
    response.setHeader('Access-Control-Allow-Origin', '*');
    response.setHeader('Accept-Ranges', 'bytes');
    response.setHeader('Cache-Control', 'no-store');
    response.setHeader('Content-Type', 'video/mp4');
    if (!request.url?.startsWith('/stream/9/70?')) { response.writeHead(404).end(); return; }
    const range = /^bytes=([0-9]+)-([0-9]*)$/.exec(request.headers.range ?? '');
    const start = range ? Number(range[1]) : 0;
    const end = range?.[2] ? Math.min(Number(range[2]), movie.length - 1) : movie.length - 1;
    if (start > end || start >= movie.length) { response.writeHead(416, { 'Content-Range': 'bytes */' + movie.length }).end(); return; }
    if (range) { response.statusCode = 206; response.setHeader('Content-Range', 'bytes ' + start + '-' + end + '/' + movie.length); }
    response.setHeader('Content-Length', end - start + 1);
    const observation = { start, end, bytesSent: 0, finished: false };
    requests.push(observation);
    const cursor = held ? (denyNewMetadata ? start : Math.max(start, Math.min(end + 1, initialBytes))) : end + 1;
    response.flushHeaders();
    if (cursor > start) { response.write(movie.subarray(start, cursor)); observation.bytesSent += cursor - start; }
    if (cursor > end) { observation.finished = true; response.end(); }
    else {
      pending.set(response, { observation, cursor });
      response.once('close', () => pending.delete(response));
    }
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const closeServer = async () => { server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve())); };
  let player: Page | undefined;
  try {
    const port = (server.address() as { port: number }).port;
    await desktopFixture(page, { streamingPort: port, video: true, settings: { viewMode: 'grid' }, desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'Buffering regression.mp4', size: movie.length, file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }] });
    await page.unroute('http://localhost:' + port + '/**');
    await page.goto('/');
    const card = page.getByRole('group', { name: 'Buffering regression.mp4', exact: true });
    await card.hover();
    const opening = page.waitForEvent('popup');
    await card.getByRole('button', { name: 'Preview Buffering regression.mp4', exact: true }).click();
    player = await opening;
    if (noInitialMetadata) await expect(player.getByRole('heading', { name: 'Buffering regression.mp4', exact: true })).toBeVisible();
    else await expect.poll(() => player!.locator('video').first().evaluate(media => (media as HTMLVideoElement).currentTime)).toBeGreaterThan(0.5);
    return {
      player, requests,
      denyRetryMetadata: () => { denyNewMetadata = true; },
      release: () => {
        held = false;
        for (const [response, state] of pending) {
          if (!response.destroyed) { response.end(movie.subarray(state.cursor, state.observation.end + 1)); state.observation.bytesSent += state.observation.end + 1 - state.cursor; state.observation.finished = true; }
        }
        pending.clear();
      },
      close: async () => { if (player && !player.isClosed()) await player.close(); await closeServer(); },
    };
  } catch (error) { if (player && !player.isClosed()) await player.close(); await closeServer(); throw error; }
}

async function snapshot(player: Page) {
  return player.locator('video').first().evaluate(element => {
    const media = element as HTMLVideoElement;
    const ranges = Array.from({ length: media.buffered.length }, (_, index) => ({ start: media.buffered.start(index), end: media.buffered.end(index) }));
    const current = ranges.find(range => range.start <= media.currentTime + 0.01 && range.end >= media.currentTime);
    return { time: media.currentTime, paused: media.paused, seeking: media.seeking, readyState: media.readyState, networkState: media.networkState, bufferAhead: current ? Math.max(0, current.end - media.currentTime) : 0, error: media.error?.code ?? null, ranges };
  });
}
async function attachObservation(name: string, data: unknown) {
  await test.info().attach(name, { body: JSON.stringify(data, null, 2), contentType: 'application/json' });
}

test('a stalled notification with playable buffered media does not obscure ongoing video', async ({ page }) => {
  const media = await fixture(page);
  try {
    const before = await snapshot(media.player);
    expect(before.bufferAhead).toBeGreaterThan(5);
    await media.player.locator('video').first().evaluate(element => element.dispatchEvent(new Event('stalled')));
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(before.time + 0.5);
    await attachObservation('buffered-stalled-event', { boundary: 'Synthetic stalled event on the real decoding video; actual media and HTTP bytes', before, after: await snapshot(media.player), requests: media.requests });
    await expect(media.player.getByRole('status')).toHaveCount(0);
    await expect(media.player.getByRole('button', { name: 'Pause', exact: true })).toBeVisible();
  } finally { await media.close(); }
});

test('paused playback ignores waiting and stalled notifications and resumes from the same position', async ({ page }) => {
  const media = await fixture(page);
  try {
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    const before = await snapshot(media.player);
    expect(before.paused).toBe(true);
    await media.player.locator('video').first().evaluate(element => { element.dispatchEvent(new Event('waiting')); element.dispatchEvent(new Event('stalled')); });
    await expect(media.player.getByRole('status')).toHaveCount(0);
    await expect(media.player.getByRole('button', { name: 'Play', exact: true })).toBeVisible();
    await attachObservation('paused-media-events', { boundary: 'Synthetic media events after an actual player Pause action', before, after: await snapshot(media.player), requests: media.requests });
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(before.time + 0.5);
  } finally { await media.close(); }
});

test('a real interrupted HTTP body resumes after bytes return without restarting playback', async ({ page }) => {
  const media = await fixture(page, true);
  try {
    await expect(media.player.getByRole('status')).toContainText('Buffering', { timeout: 12_000 });
    const stalled = await snapshot(media.player);
    expect(stalled.time).toBeGreaterThan(1);
    expect(stalled.bufferAhead).toBeLessThan(1);
    expect(media.requests.some(request => !request.finished && request.bytesSent > 0)).toBe(true);
    media.release();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(stalled.time + 0.5);
    await expect(media.player.getByRole('status')).toHaveCount(0);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    expect(await nativeCalls(page, 'cmd_get_stream_info')).toHaveLength(1);
    await attachObservation('real-http-stall-recovery', { stalled, recovered: await snapshot(media.player), requests: media.requests });
  } finally { await media.close(); }
});

test('Pause while the initial HTTP body is loading cancels play intent until Play is chosen', async ({ page }) => {
  const media = await fixture(page, true, true);
  try {
    await expect(media.player.getByRole('status')).toBeVisible();
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    await expect(media.player.getByRole('button', { name: 'Play', exact: true })).toBeVisible();
    await expect(media.player.getByRole('status')).toHaveCount(0);
    // Space on the actual window surface uses the same play intent as the button.
    await media.player.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    expect(await media.player.evaluate(() => document.activeElement?.tagName)).toBe('BODY');
    await media.player.keyboard.press('Space');
    await expect(media.player.getByRole('button', { name: 'Pause', exact: true })).toBeVisible();
    await media.player.keyboard.press('Space');
    await expect(media.player.getByRole('button', { name: 'Play', exact: true })).toBeVisible();
    media.release();
    await expect.poll(async () => (await snapshot(media.player)).readyState).toBeGreaterThanOrEqual(2);
    expect((await snapshot(media.player)).paused).toBe(true);
    expect((await snapshot(media.player)).time).toBe(0);
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(0.5);
    await attachObservation('pause-initial-loading', { boundary: 'Actual Pause/Play actions and withheld initial HTTP metadata, no synthetic event', after: await snapshot(media.player), requests: media.requests });
  } finally { await media.close(); }
});

test('a nonzero HTTP stall exhausts two automatic retries and manual Retry preserves its position', async ({ page }) => {
  const media = await fixture(page, true);
  try {
    await expect(media.player.getByRole('status')).toContainText('Buffering', { timeout: 12_000 });
    const stalled = await snapshot(media.player);
    expect(stalled.time).toBeGreaterThan(1);
    // Subsequent retry nodes remain at time zero because their real HTTP body
    // supplies no metadata. Rebuilding/seek restoration is not playback progress.
    media.denyRetryMetadata();
    await expect(media.player.getByRole('alert')).toBeVisible({ timeout: 50_000 });
    expect(await nativeCalls(page, 'cmd_get_stream_info')).toHaveLength(3);
    await attachObservation('bounded-http-stall-retries', { stalled, stopped: await snapshot(media.player), requests: media.requests });
    media.release();
    await media.player.getByRole('button', { name: 'Retry', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(stalled.time + 0.5);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    expect(await nativeCalls(page, 'cmd_get_stream_info')).toHaveLength(4);
  } finally { await media.close(); }
});
