import { expect, test } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture, nativeCalls } from './desktop-fixture';

test('returning from compatibility playback restores global history, volume and speed before the window closes', async ({ page }) => {
  const scratch = mkdtempSync(join(tmpdir(), 'td-compatibility-history-'));
  let bytes: Buffer;
  try {
    const filename = join(scratch, 'original.mp4');
    execFileSync(process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg', ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=640x480:rate=12', '-t', '8', '-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-movflags', '+frag_keyframe+empty_moov+default_base_moof', filename], { windowsHide: true });
    bytes = readFileSync(filename);
  } finally {
    const resolved = realpathSync(scratch);
    if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-compatibility-history-')) throw new Error('Invalid compatibility media directory');
    rmSync(resolved, { recursive: true, force: true });
  }
  const server = createServer((request, response) => {
    response.setHeader('Access-Control-Allow-Origin', '*');
    response.setHeader('Accept-Ranges', 'bytes');
    response.setHeader('Content-Type', 'video/mp4');
    const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? '');
    const start = range ? Number(range[1]) : 0;
    const end = range?.[2] ? Math.min(Number(range[2]), bytes.length - 1) : bytes.length - 1;
    if (range) { response.statusCode = 206; response.setHeader('Content-Range', 'bytes ' + start + '-' + end + '/' + bytes.length); }
    response.end(bytes.subarray(start, end + 1));
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    const port = (server.address() as { port: number }).port;
    await desktopFixture(page, { streamingPort: port, video: true, transcode: {}, settings: { viewMode: 'grid' }, desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'Compatibility history.mp4', size: bytes.length, file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }] });
    await page.unroute('http://localhost:' + port + '/**');
    await page.goto('/');
    const card = page.getByRole('group', { name: 'Compatibility history.mp4', exact: true });
    await card.hover();
    const popupPromise = page.waitForEvent('popup');
    await card.getByRole('button', { name: 'Preview Compatibility history.mp4', exact: true }).click();
    const player = await popupPromise;
    await expect.poll(() => player.locator('video').first().evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(480);
    await player.getByRole('button', { name: 'More playback options', exact: true }).click();
    await player.getByRole('menuitem', { name: 'Compatibility playback', exact: true }).click();
    const compatibility = player.getByRole('dialog', { name: 'Compatibility history.mp4', exact: true });
    await expect.poll(() => compatibility.locator('video').evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(480);
    await compatibility.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect(compatibility).toHaveCount(0);
    await expect.poll(() => player.locator('video').first().evaluate(video => (video as HTMLVideoElement).videoHeight)).toBe(480);
    const volume = player.getByRole('slider', { name: 'Playback volume', exact: true });
    await volume.focus();
    await volume.press('Home');
    for (let at = 0; at < 7; at++) await volume.press('ArrowRight');
    await player.getByRole('combobox', { name: 'Playback speed', exact: true }).selectOption('1.5');
    const seek = player.getByRole('slider', { name: 'Playback progress', exact: true });
    await seek.focus();
    await seek.press('Home');
    for (let at = 0; at < 40; at++) await seek.press('ArrowRight');
    expect(await player.locator('video').first().evaluate(video => (video as HTMLVideoElement).currentTime)).toBeCloseTo(4, 1);
    await player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect.poll(() => player.locator('video').first().evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThanOrEqual(4);
    await player.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect.poll(() => player.isClosed()).toBe(true);
    const saved = (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'progress').at(-1)?.args.mutation;
    expect(saved?.positionMs).toBeGreaterThanOrEqual(4000);
    expect(saved?.volume).toBeCloseTo(0.35);
    expect(saved?.speed).toBe(1.5);
  } finally { server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve())); }
});
