import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createServer, type Server } from 'node:http';
import { mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Real Chromium decoding, an independent player window and a loopback HTTP media server.
// Native transcode preparation/status is controlled; FFmpeg creates the MP4/HLS bytes.
let original: Buffer;
let hlsFiles: Map<string, Buffer>;
test.beforeAll(() => {
  const scratch = mkdtempSync(join(tmpdir(), 'td-hls-lifecycle-'));
  try {
    const ffmpeg = process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg';
    const input = join(scratch, 'original.mp4');
    execFileSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=640x480:rate=12', '-t', '8', '-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-movflags', '+frag_keyframe+empty_moov+default_base_moof', input], { windowsHide: true });
    execFileSync(ffmpeg, ['-v', 'error', '-i', input, '-vf', 'scale=480:360', '-c:v', 'libx264', '-preset', 'ultrafast', '-g', '12', '-keyint_min', '12', '-sc_threshold', '0', '-f', 'hls', '-hls_time', '1', '-hls_list_size', '0', '-hls_flags', 'independent_segments', '-hls_segment_filename', join(scratch, 'segment%03d.ts'), join(scratch, 'index.m3u8')], { windowsHide: true });
    original = readFileSync(input);
    hlsFiles = new Map(readdirSync(scratch).filter(name => name.endsWith('.ts') || name.endsWith('.m3u8')).map(name => [name, readFileSync(join(scratch, name))]));
  } finally {
    const resolved = realpathSync(scratch);
    if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-hls-lifecycle-')) throw new Error('Invalid media scratch directory');
    rmSync(resolved, { recursive: true, force: true });
  }
});

type Transcode = NonNullable<Parameters<typeof desktopFixture>[1]>['transcode'];
async function fixture(page: Page, transcode: Transcode) {
  const requests: string[] = [];
  const server: Server = createServer((request, response) => {
    const pathname = new URL(request.url!, 'http://localhost').pathname;
    requests.push(pathname);
    const bytes = pathname.startsWith('/stream/') ? original : pathname.startsWith('/hls/') ? hlsFiles.get(basename(pathname)) : undefined;
    response.setHeader('Access-Control-Allow-Origin', '*');
    // Match the native media server: cross-origin fetch must be able to verify
    // the advertised byte range before MSE accepts the response body.
    response.setHeader('Access-Control-Expose-Headers', 'Content-Range, Accept-Ranges, Content-Length');
    response.setHeader('Accept-Ranges', 'bytes');
    if (!bytes) { response.writeHead(404).end(); return; }
    response.setHeader('Content-Type', pathname.endsWith('.m3u8') ? 'application/vnd.apple.mpegurl' : pathname.endsWith('.ts') ? 'video/mp2t' : 'video/mp4');
    const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? '');
    const start = range ? Number(range[1]) : 0;
    const end = range?.[2] ? Math.min(Number(range[2]), bytes.length - 1) : bytes.length - 1;
    if (start >= bytes.length) { response.writeHead(416).end(); return; }
    if (range) { response.statusCode = 206; response.setHeader('Content-Range', 'bytes ' + start + '-' + end + '/' + bytes.length); }
    response.setHeader('Content-Length', end - start + 1);
    response.end(bytes.subarray(start, end + 1));
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const shutdown = async () => { server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve())); };
  try {
    const port = (server.address() as { port: number }).port;
    await desktopFixture(page, { streamingPort: port, video: true, transcode, settings: { viewMode: 'grid' }, desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'HLS lifecycle.mp4', size: original.length, file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }] });
    // Remove only this fixture's generic offline route so Chromium reaches the real HTTP server.
    await page.unroute('http://localhost:' + port + '/**');
    await page.goto('/');
    const card = page.getByRole('group', { name: 'HLS lifecycle.mp4', exact: true });
    await card.hover();
    const popupPromise = page.waitForEvent('popup', { timeout: 10000 });
    await card.getByRole('button', { name: 'Preview HLS lifecycle.mp4', exact: true }).click();
    const player = await popupPromise;
    await expect.poll(() => player.locator('video').first().evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(480);
    const rangeProof = await player.evaluate(async url => {
      const response = await fetch(url, { headers: { Range: 'bytes=0-0' } });
      const proof = { status: response.status, range: response.headers.get('Content-Range'), length: response.headers.get('Content-Length') };
      await response.body?.cancel();
      return proof;
    }, 'http://localhost:' + port + '/stream/9/70');
    expect(rangeProof).toEqual({ status: 206, range: 'bytes 0-0/' + original.length, length: '1' });
    await player.getByRole('button', { name: 'More playback options', exact: true }).click();
    await player.getByRole('menuitem', { name: 'Compatibility playback', exact: true }).click();
    const dialog = player.getByRole('dialog', { name: 'HLS lifecycle.mp4', exact: true });
    await expect(dialog.getByRole('button', { name: '360p', exact: true })).toBeEnabled();
    await expect.poll(() => dialog.locator('video').evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(480);
    const close = async () => { if (!player.isClosed()) await player.close(); await shutdown(); };
    return { player, dialog, requests, close };
  } catch (error) { await shutdown(); throw error; }
}

async function originalKeepsPlaying(dialog: Awaited<ReturnType<typeof fixture>>['dialog']) {
  await expect.poll(() => dialog.locator('video').evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(480);
  await expect.poll(() => dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1.5);
  await expect(dialog.getByRole('button', { name: 'Cancel', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Original', exact: true })).toHaveClass(/bg-telegram-primary/);
}

test('switching to Original rejects a late preparation and leaves the actual original video playing', async ({ page }) => {
  const media = await fixture(page, { holdPrepare: true, status: 'caching' });
  try {
    await media.dialog.getByRole('button', { name: '360p', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_prepare_transcoded_stream')).length).toBe(1);
    await media.dialog.getByRole('button', { name: 'Original', exact: true }).click();
    await page.evaluate(() => (window as any).__desktopTest.transcode.releasePreparations('started'));
    await originalKeepsPlaying(media.dialog);
    expect(await nativeCalls(page, 'cmd_get_transcode_status')).toHaveLength(0);
    expect(media.requests.filter(path => path.startsWith('/hls/'))).toHaveLength(0);
  } finally { await media.close(); }
});

test('Cancel rejects a late status response instead of restoring the loading overlay', async ({ page }) => {
  const media = await fixture(page, { holdStatus: true });
  try {
    await media.dialog.getByRole('button', { name: '360p', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_get_transcode_status')).length).toBeGreaterThan(0);
    await media.dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_cancel_transcode')).length).toBe(1);
    await page.evaluate(() => (window as any).__desktopTest.transcode.releaseStatuses('caching'));
    await originalKeepsPlaying(media.dialog);
    expect(media.requests.filter(path => path.startsWith('/hls/'))).toHaveLength(0);
  } finally { await media.close(); }
});

test('a new selected quality rejects an older ready preparation and plays only its own HLS job', async ({ page }) => {
  const media = await fixture(page, { holdPrepare: true });
  try {
    await media.dialog.getByRole('button', { name: '360p', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_prepare_transcoded_stream')).length).toBe(1);
    await media.dialog.getByRole('button', { name: '480p', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_prepare_transcoded_stream')).length).toBe(2);
    await page.evaluate(() => (window as any).__desktopTest.transcode.releasePreparations('ready', '480p'));
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(360);
    await page.evaluate(() => (window as any).__desktopTest.transcode.releasePreparations('ready', '360p'));
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(1.5);
    expect(media.requests.filter(path => path.startsWith('/hls/fixture-transcode-1/'))).toHaveLength(0);
    expect(media.requests.some(path => path.startsWith('/hls/fixture-transcode-2/'))).toBe(true);
  } finally { await media.close(); }
});

test('a failed HLS preparation retries through real HLS decoding and returns to Original', async ({ page }) => {
  const media = await fixture(page, { failPreparations: 1 });
  try {
    await media.dialog.getByRole('button', { name: '360p', exact: true }).click();
    await expect(media.dialog.getByRole('button', { name: 'Retry', exact: true })).toBeVisible();
    await media.dialog.getByRole('button', { name: 'Retry', exact: true }).click();
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(360);
    await expect.poll(() => media.dialog.locator('video').evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(0.5);
    expect(media.requests.some(path => path.startsWith('/hls/fixture-transcode-2/'))).toBe(true);
    await media.dialog.getByRole('button', { name: 'Original', exact: true }).click();
    await originalKeepsPlaying(media.dialog);
  } finally { await media.close(); }
});
