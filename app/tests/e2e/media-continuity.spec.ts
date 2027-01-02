import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createServer, type ServerResponse } from 'node:http';
import { mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Production Drive -> independent player -> real HTTP Range bodies and actual
// Chromium audio/video decoding. Telegram and the native command boundary are
// controlled; installed Windows, the reporter's movie and live Telegram remain
// separate acceptance. The three source clips have different colors and tones.
const seconds = 6;
let movies: Buffer[];
let denseMovie: Buffer;
const hlsFiles = new Map<string, Buffer>();
let hlsManifest = '';
test.beforeAll(() => {
  const root = mkdtempSync(join(tmpdir(), 'td-continuity-e2e-'));
  try {
    const ffmpeg = process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg';
    movies = ['0x18465a', '0x63503a', '0x354d3c'].map((color, index) => {
      const filename = join(root, 'part-' + index + '.mp4');
      execFileSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', 'color=c=' + color + ':s=320x180:r=24',
        '-f', 'lavfi', '-i', 'sine=frequency=' + (330 + index * 220) + ':sample_rate=48000',
        '-t', String(seconds), '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '1', '-g', '24', '-keyint_min', '24', '-sc_threshold', '0',
        '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-b:a', '64k', '-movflags', '+faststart', filename], { windowsHide: true });
      execFileSync(ffmpeg, ['-v', 'error', '-i', filename, '-c', 'copy', '-f', 'hls', '-hls_time', '2', '-hls_list_size', '0',
        '-hls_playlist_type', 'vod', '-hls_flags', 'independent_segments', '-hls_segment_filename', join(root, 'part-' + index + '-%02d.ts'), join(root, 'part-' + index + '.m3u8')], { windowsHide: true });
      return readFileSync(filename);
    });
    for (const name of readdirSync(root).filter(name => name.endsWith('.ts'))) hlsFiles.set(name, readFileSync(join(root, name)));
    hlsManifest = '#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n';
    for (let index = 0; index < 3; index++) {
      if (index > 0) hlsManifest += '#EXT-X-DISCONTINUITY\n';
      const lines = readFileSync(join(root, 'part-' + index + '.m3u8'), 'utf8').split(/\r?\n/);
      for (let at = 0; at < lines.length; at++) if (lines[at].startsWith('#EXTINF:')) hlsManifest += lines[at] + '\n' + lines[++at] + '?token=fixture-limited-hls\n';
    }
    hlsManifest += '#EXT-X-ENDLIST\n';
    // Real CBR access units make the 16 MiB background limit insufficient for
    // twelve seconds. Leaving moov at the tail also exercises metadata ranges.
    const densePath = join(root, 'dense-trailing-moov.mp4');
    execFileSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', 'color=c=0x18465a:s=320x180:r=24',
      '-f', 'lavfi', '-i', 'sine=frequency=330:sample_rate=48000', '-t', '20',
      '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '1', '-g', '24', '-keyint_min', '24',
      '-sc_threshold', '0', '-pix_fmt', 'yuv420p', '-b:v', '12M', '-minrate', '12M', '-maxrate', '12M',
      '-bufsize', '12M', '-x264-params', 'nal-hrd=cbr:filler=1', '-c:a', 'aac', '-b:a', '64k', densePath], { windowsHide: true });
    denseMovie = readFileSync(densePath);
  } finally {
    const resolved = realpathSync(root);
    if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-continuity-e2e-')) throw new Error('Unsafe continuity fixture directory');
    rmSync(resolved, { recursive: true, force: true });
  }
});

interface ReadObservation { message: number; start: number; end: number; bytes: number; finished: boolean; at: number }
interface SplitControl { holdHlsOpen?: boolean; holdManifest?: boolean; failManifest?: boolean; sourceMovies?: Buffer[]; sourceSeconds?: number }
async function openSplit(page: Page, holdNext = false, hls = false, trackBuffers = false, control: SplitControl = {}) {
  let held = holdNext;
  let manifestHeld = control.holdManifest ?? false;
  let manifestFails = control.failManifest ?? false;
  let directFails = false;
  const clipMovies = control.sourceMovies ?? movies;
  const clipSeconds = control.sourceSeconds ?? seconds;
  const reads: ReadObservation[] = [];
  const hlsReads: string[] = [];
  const pending = new Map<ServerResponse, { bytes: Buffer; read: ReadObservation }>();
  const pendingManifests = new Map<ServerResponse, Buffer>();
  const server = createServer((request, response) => {
    response.setHeader('Access-Control-Allow-Origin', '*');
    response.setHeader('Access-Control-Expose-Headers', 'Content-Range, Accept-Ranges, Content-Length');
    response.setHeader('Accept-Ranges', 'bytes');
    response.setHeader('Cache-Control', 'no-store');
    response.setHeader('Content-Type', 'video/mp4');
    const pathname = new URL(request.url!, 'http://localhost').pathname;
    if (/^\/media-hls\/fixture(?:-\d+)?\//u.test(pathname)) {
      hlsReads.push(pathname);
      const name = basename(pathname);
      const bytes = name === 'index.m3u8' ? Buffer.from(hlsManifest) : hlsFiles.get(name);
      if (!bytes || !request.url?.includes('token=fixture-limited-hls')) { response.writeHead(404).end(); return; }
      if (manifestFails) { response.writeHead(503).end('Controlled HLS source failure'); return; }
      response.setHeader('Content-Type', name.endsWith('.m3u8') ? 'application/vnd.apple.mpegurl' : 'video/mp2t');
      response.setHeader('Content-Length', bytes.length);
      if (manifestHeld && name === 'index.m3u8') {
        response.flushHeaders(); pendingManifests.set(response, bytes);
        response.once('close', () => pendingManifests.delete(response)); return;
      }
      response.end(bytes); return;
    }
    const message = Number(/^\/stream\/9\/(70|71|72)(?:\?|$)/.exec(request.url ?? '')?.[1]);
    const movie = clipMovies[message - 70];
    if (!movie) { response.writeHead(404).end(); return; }
    if (directFails) { response.writeHead(503).end('Controlled direct source failure'); return; }
    const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? '');
    const start = range ? Number(range[1]) : 0;
    const end = range?.[2] ? Math.min(Number(range[2]), movie.length - 1) : movie.length - 1;
    if (start > end || start >= movie.length) { response.writeHead(416, { 'Content-Range': 'bytes */' + movie.length }).end(); return; }
    if (range) { response.statusCode = 206; response.setHeader('Content-Range', 'bytes ' + start + '-' + end + '/' + movie.length); }
    const bytes = movie.subarray(start, end + 1);
    response.setHeader('Content-Length', bytes.length);
    const read = { message, start, end, bytes: 0, finished: false, at: performance.now() };
    reads.push(read);
    response.flushHeaders();
    if (held && message === 71) { pending.set(response, { bytes, read }); response.once('close', () => pending.delete(response)); }
    else { read.bytes = bytes.length; read.finished = true; response.end(bytes); }
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  let player: Page | undefined;
  const release = () => {
    held = false;
    for (const [response, state] of pending) if (!response.destroyed) { state.read.bytes = state.bytes.length; state.read.finished = true; response.end(state.bytes); }
    pending.clear();
  };
  const releaseManifest = () => {
    manifestHeld = false;
    for (const [response, bytes] of pendingManifests) if (!response.destroyed) response.end(bytes);
    pendingManifests.clear();
  };
  const failSources = (failHls: boolean, failDirect = false) => { manifestFails = failHls; directFails = failDirect; };
  const close = async () => {
    if (player && !player.isClosed()) {
      await test.info().attach('playback-final-observation', { body: JSON.stringify({ reads, hlsReads, media: await player.locator('video').evaluateAll(elements => elements.map(element => {
        const media = element as HTMLVideoElement;
        return { message: media.dataset.messageId, active: media.dataset.active, source: media.currentSrc, time: media.currentTime, duration: media.duration, paused: media.paused, ended: media.ended, seeking: media.seeking, width: media.videoWidth, height: media.videoHeight, rate: media.playbackRate, ready: media.readyState, error: media.error?.code ?? null,
          buffered: Array.from({ length: media.buffered.length }, (_, index) => ({ start: media.buffered.start(index), end: media.buffered.end(index) })) };
      })).catch(() => []) }, null, 2), contentType: 'application/json' });
      await player.close();
    }
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  };
  try {
    const port = (server.address() as { port: number }).port;
    await desktopFixture(page, { streamingPort: port, video: true, multipleProfiles: true,
      ...(hls ? { mediaHls: { sessionId: 'fixture', playlistUrl: 'http://localhost:' + port + '/media-hls/fixture/index.m3u8?token=fixture-limited-hls', durationSecs: seconds * 3, partDurations: [seconds, seconds, seconds] } } : {}),
      settings: { viewMode: 'grid' }, desktopFiles: [{
      id: 70, key: '9:70', folder_id: 9, name: 'Continuous movie.mp4', size: clipMovies.reduce((sum, movie) => sum + movie.length, 0),
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain',
      split_media: { kind: 'video', caption_message_id: 70, parts: clipMovies.map((movie, index) => ({ message_id: 70 + index, part_index: index + 1, size: movie.length, duration_secs: clipSeconds, name: 'part-' + index + '.mp4' })) },
    }] });
    if (trackBuffers) await page.context().addInitScript(() => {
      const buffers: SourceBuffer[] = [];
      (window as any).__continuityBuffers = buffers;
      const original = MediaSource.prototype.addSourceBuffer;
      MediaSource.prototype.addSourceBuffer = function(type: string) { const buffer = original.call(this, type); buffers.push(buffer); return buffer; };
    });
    await page.unroute('http://localhost:' + port + '/**');
    await page.goto('/');
    if (control.holdHlsOpen) await page.evaluate(() => {
      // Only the native IPC boundary is gated. The candidate still loads real
      // HTTP bytes and decodes in the production player after release.
      let release: (() => void) | undefined;
      const gate = new Promise<void>(resolve => { release = resolve; });
      const state = { held: true, opens: 0, release: () => { state.held = false; release?.(); } };
      (window as any).__continuityHlsGate = state;
      const internals = (window as any).__TAURI_INTERNALS__;
      const invoke = internals.invoke;
      internals.invoke = async (command: string, args: unknown) => {
        const reply = invoke(command, args);
        if (command === 'cmd_media_hls_open') {
          const attempt = ++state.opens;
          if (state.held) await gate;
          const value = await reply;
          const sessionId = attempt === 1 ? 'fixture' : 'fixture-' + attempt;
          return { ...value, session_id: sessionId, playlist_url: value.playlist_url.replace('/fixture/', '/' + sessionId + '/') };
        }
        return reply;
      };
    });
    await page.getByRole('group', { name: 'Private A folder', exact: true }).getByText('Private A folder', { exact: true }).click();
    const card = page.getByRole('group', { name: 'Continuous movie.mp4', exact: true });
    await card.hover();
    const opening = page.waitForEvent('popup');
    await card.getByRole('button', { name: 'Preview Continuous movie.mp4', exact: true }).click();
    player = await opening;
    await expect.poll(() => player!.locator('video:visible').first().evaluate(media => (media as HTMLVideoElement).currentTime)).toBeGreaterThan(0.25);
    return { player, reads, hlsReads, release, releaseManifest, failSources, releaseHlsOpen: () => page.evaluate(() => (window as any).__continuityHlsGate.release()), close };
  } catch (error) { await close(); throw error; }
}

async function snapshot(player: Page) {
  return player.locator('video:visible').first().evaluate(element => {
    const media = element as HTMLVideoElement;
    return { source: media.currentSrc, message: media.dataset.messageId, time: media.currentTime, paused: media.paused, ready: media.readyState, error: media.error?.code ?? null };
  });
}
async function globalPosition(page: Page) {
  const saves = await nativeCalls(page, 'cmd_playback_mutate');
  return saves.filter(call => call.args.mutation.type === 'progress').at(-1)?.args.mutation.positionMs ?? 0;
}
async function selectChapter(player: Page, index: number) {
  const oldSelect = player.getByRole('combobox', { name: 'Segments', exact: true });
  if (await oldSelect.count()) await oldSelect.selectOption(String(index));
  else {
    await player.getByRole('button', { name: 'Chapters', exact: true }).click();
    await player.getByRole('menuitemradio', { name: new RegExp('Chapter ' + (index + 1)) }).click();
  }
}

test('paused cross-part selection becomes ready without a permanent loading overlay', async ({ page }) => {
  const media = await openSplit(page);
  try {
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    await selectChapter(media.player, 2);
    await expect.poll(async () => (await snapshot(media.player)).ready).toBeGreaterThanOrEqual(2);
    expect((await snapshot(media.player)).paused).toBe(true);
    await expect(media.player.locator('.media-window-status')).toHaveCount(0);
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(0.5);
    await media.player.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect.poll(() => globalPosition(page)).toBeGreaterThanOrEqual(seconds * 2 * 1000);
  } finally { await media.close(); }
});

test('a prepared next media element is promoted and all three distinct clips actually play', async ({ page }) => {
  const media = await openSplit(page);
  try {
    await expect.poll(() => media.reads.some(read => read.message === 71 && read.bytes > 0)).toBe(true);
    // Follow the real next playback element through its transition, rather than
    // asserting a helper return value or merely watching a part-label change.
    await media.player.locator('video').evaluateAll(elements => {
      for (const element of elements) { const video = element as HTMLVideoElement; if (video.src.includes('/71?') || video.dataset.messageId === '71') video.dataset.e2ePrepared = 'next'; }
    });
    await expect.poll(async () => { const current = await snapshot(media.player); return (current.message === '71' || current.source.includes('/71?')) && current.time > 0.35; }, { timeout: 12_000 }).toBe(true);
    const second = await snapshot(media.player);
    expect(await media.player.locator('video:visible').first().getAttribute('data-e2e-prepared')).toBe('next');
    await expect.poll(async () => { const current = await snapshot(media.player); return (current.message === '72' || current.source.includes('/72?')) && current.time > 0.35; }, { timeout: 12_000 }).toBe(true);
    expect((await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish')).toHaveLength(0);
    await expect.poll(async () => (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish').length, { timeout: 12_000 }).toBe(1);
    expect(media.reads.filter(read => read.message === 71).length).toBeLessThan(10);
    expect(media.reads.filter(read => read.message === 72).length).toBeLessThan(10);
    await test.info().attach('three-part-playback', { body: JSON.stringify({ second, third: await snapshot(media.player), reads: media.reads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('a withheld second segment waits at the boundary and resumes without marking the movie finished', async ({ page }) => {
  const media = await openSplit(page, true);
  try {
    await expect.poll(() => media.reads.some(read => read.message === 71 && !read.finished)).toBe(true);
    const next = media.player.locator('video[data-message-id="71"][data-active="true"]');
    await expect(next).toHaveCount(1, { timeout: 12_000 });
    const previous = media.player.locator('video[data-message-id="70"]');
    await expect(previous).toBeVisible();
    await expect(previous).toHaveAttribute('data-active', 'false');
    expect(await next.evaluate(element => (element as HTMLVideoElement).readyState)).toBeLessThan(2);
    expect((await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish')).toHaveLength(0);
    await expect(media.player.locator('.media-window-status')).toBeVisible();
    media.release();
    await expect(next).toBeVisible();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(0.5);
    await expect(media.player.locator('.media-window-status')).toHaveCount(0);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    await test.info().attach('withheld-next-part', { body: JSON.stringify({ recovered: await snapshot(media.player), reads: media.reads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('a withheld next source keeps the previous decoded frame visible until actual next-source decoding resumes', async ({ page }) => {
  const media = await openSplit(page, true);
  try {
    await expect.poll(() => media.reads.some(read => read.message === 71 && !read.finished)).toBe(true);
    const previous = media.player.locator('video[data-message-id="70"]');
    await previous.evaluate(element => { (element as HTMLElement).dataset.e2eLastFrame = 'retained'; });
    const next = media.player.locator('video[data-message-id="71"]');
    await expect(next).toHaveAttribute('data-active', 'true', { timeout: 12000 });
    await expect(media.player.locator('.media-window-status')).toBeVisible();
    // The HTTP body for source 71 is genuinely withheld. A visible decoded
    // frame must still belong to the already-ended source, not a black player.
    await expect(previous).toBeVisible();
    await expect(previous).toHaveAttribute('data-e2e-last-frame', 'retained');
    const lastFrame = await previous.evaluate(element => {
      const video = element as HTMLVideoElement;
      return { time: video.currentTime, paused: video.paused, ready: video.readyState, width: video.videoWidth, height: video.videoHeight };
    });
    expect(lastFrame.time).toBeGreaterThan(seconds - 0.1);
    expect(lastFrame.paused).toBe(true);
    expect(lastFrame.ready).toBeGreaterThanOrEqual(2);
    expect(lastFrame.width).toBe(320);
    expect(lastFrame.height).toBe(180);
    expect((await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish')).toHaveLength(0);
    media.release();
    await expect(next).toBeVisible();
    await expect.poll(() => next.evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(0.5);
    await expect(previous).toHaveCount(0);
    await expect(media.player.locator('.media-window-status')).toHaveCount(0);
    await test.info().attach('held-boundary-last-frame', { body: JSON.stringify({ lastFrame, recovered: await snapshot(media.player), reads: media.reads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('cinema controls keep uncommon actions in a keyboard accessible menu', async ({ page }) => {
  const media = await openSplit(page);
  try {
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    await expect(media.player.getByRole('slider', { name: 'Playback progress', exact: true })).toBeVisible();
    await expect(media.player.getByRole('button', { name: 'Use local player', exact: true })).toHaveCount(0);
    const more = media.player.getByRole('button', { name: 'More playback options', exact: true });
    await more.click();
    const menu = media.player.getByRole('menu', { name: 'More playback options', exact: true });
    await expect(menu).toBeVisible();
    await expect(menu.getByRole('menuitem', { name: 'Use local player', exact: true })).toBeVisible();
    await media.player.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    expect(media.player.isClosed()).toBe(false);
    await expect(more).toBeFocused();
    await media.player.screenshot({ path: test.info().outputPath('player-desktop.png') });
    await test.info().attach('player-desktop', { path: test.info().outputPath('player-desktop.png'), contentType: 'image/png' });
    await media.player.setViewportSize({ width: 800, height: 600 });
    const bounds = await media.player.locator('.media-window-controls').boundingBox();
    expect(bounds).not.toBeNull();
    expect(bounds!.x).toBeGreaterThanOrEqual(0);
    expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(800);
    expect(bounds!.height).toBeLessThanOrEqual(140);
    await media.player.screenshot({ path: test.info().outputPath('player-compact.png') });
    await test.info().attach('player-compact', { path: test.info().outputPath('player-compact.png'), contentType: 'image/png' });
  } finally { await media.close(); }
});

test('a retained source can seek after its completed MSE buffer is reclaimed', async ({ page }) => {
  const media = await openSplit(page, false, false, true);
  try {
    await expect.poll(async () => { const current = await snapshot(media.player); return current.message === '71' && current.source.startsWith('blob:') && current.time > 0.5; }, { timeout: 12_000 }).toBe(true);
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    const before = media.reads.filter(read => read.message === 71).length;
    const preparedBuffers = await page.evaluate(() => ((window as any).__continuityBuffers as SourceBuffer[]).map(value => {
      try { return { updating: value.updating, ranges: Array.from({ length: value.buffered.length }, (_, index) => ({ start: value.buffered.start(index), end: value.buffered.end(index) })) }; }
      catch { return { detached: true, ranges: [] }; }
    }));
    await test.info().attach('prepared-mse-buffers', { body: JSON.stringify(preparedBuffers, null, 2), contentType: 'application/json' });
    // Controlled browser eviction boundary, on the real MSE/HTTP pipeline.
    // Native storage and Telegram are not exercised by this browser journey.
    await page.evaluate(async () => {
      const buffer = ((window as any).__continuityBuffers as SourceBuffer[]).find(value => { try { return value.buffered.length && value.buffered.start(0) < 0.1 && value.buffered.end(0) > 2; } catch { return false; } });
      if (!buffer) throw new Error('The real next-source buffer was not prepared');
      if (buffer.updating) await new Promise<void>(resolve => buffer.addEventListener('updateend', () => resolve(), { once: true }));
      await new Promise<void>(resolve => { buffer.addEventListener('updateend', () => resolve(), { once: true }); buffer.remove(0, 2); });
    });
    await selectChapter(media.player, 1);
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(0.5);
    expect(media.reads.filter(read => read.message === 71).length).toBeGreaterThan(before);
    expect(media.reads.filter(read => read.message === 71).length).toBeLessThan(10);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    await test.info().attach('reclaimed-mse-seek', { body: JSON.stringify({ current: await snapshot(media.player), reads: media.reads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('changing accounts closes the HLS player and releases its limited session', async ({ page }) => {
  const media = await openSplit(page, false, true);
  try {
    await expect.poll(() => media.hlsReads.some(path => path.endsWith('/index.m3u8'))).toBe(true);
    await page.getByRole('button', { name: /^Accounts.*Alice/ }).click();
    await page.getByRole('dialog', { name: 'Accounts', exact: true }).getByRole('group', { name: /Bob/ }).getByRole('button', { name: /^Switch/ }).click();
    await expect.poll(() => media.player.isClosed()).toBe(true);
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_close')).some(call => call.args.sessionId === 'fixture')).toBe(true);
    expect(await nativeCalls(page, 'cmd_switch_profile')).toEqual([{ command: 'cmd_switch_profile', args: { ownerId: '202' } }]);
  } finally { await media.close(); }
});

test('an account validation failure stops HLS without reopening old-account sources', async ({ page }) => {
  const media = await openSplit(page, false, true);
  try {
    await expect.poll(async () => (await snapshot(media.player)).source).toMatch(/^blob:/);
    const reads = media.reads.length;
    // Controlled native account replacement without a frontend profile event:
    // the production periodic save must still reject and fence the old player.
    await page.evaluate(() => { (window as any).__desktopTest.owner = '202'; });
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_close')).filter(call => call.args.sessionId === 'fixture').length, { timeout: 10_000 }).toBe(1);
    await expect.poll(async () => (await snapshot(media.player)).paused).toBe(true);
    expect(media.reads.length).toBe(reads);
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect(media.player.getByRole('alert')).toBeVisible();
    expect((await snapshot(media.player)).paused).toBe(true);
    expect(media.reads.length).toBe(reads);
  } finally { await media.close(); }
});

test('one HLS entry decodes and seeks into an uncached third part with global history', async ({ page }) => {
  const media = await openSplit(page, false, true);
  try {
    await expect.poll(() => media.hlsReads.some(path => path.endsWith('/index.m3u8'))).toBe(true);
    await expect.poll(async () => (await snapshot(media.player)).source).toMatch(/^blob:/);
    expect(await media.player.locator('video:visible').count()).toBe(1);
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    await selectChapter(media.player, 2);
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThanOrEqual(seconds * 2);
    expect((await snapshot(media.player)).paused).toBe(true);
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(seconds * 2 + 0.5);
    expect(media.hlsReads.some(path => path.includes('part-2-'))).toBe(true);
    expect((await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish')).toHaveLength(0);
    await media.player.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect.poll(() => globalPosition(page)).toBeGreaterThanOrEqual(seconds * 2 * 1000);
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_close')).some(call => call.args.sessionId === 'fixture')).toBe(true);
    await test.info().attach('unified-hls-playback', { body: JSON.stringify({ hlsReads: media.hlsReads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('an unready HLS candidate keeps the current source playing until real candidate frames are ready', async ({ page }) => {
  const media = await openSplit(page, false, true, false, { holdHlsOpen: true, holdManifest: true });
  try {
    const before = await snapshot(media.player);
    expect(before.source).toMatch(/^http:/);
    await media.player.locator('video:visible').first().evaluate(element => { (element as HTMLElement).dataset.e2eCurrent = 'retained'; });
    await media.releaseHlsOpen();
    await expect.poll(() => media.hlsReads.some(path => path.endsWith('/index.m3u8'))).toBe(true);
    // A server that has sent headers but no manifest cannot have prepared a
    // decodable candidate. The existing visible video must continue advancing.
    await expect(media.player.locator('video:visible').first()).toHaveAttribute('data-e2e-current', 'retained');
    await expect.poll(async () => (await snapshot(media.player)).time, { timeout: 3000 }).toBeGreaterThan(before.time + 0.35);
    expect((await snapshot(media.player)).source).toBe(before.source);
    media.releaseManifest();
    await expect.poll(async () => (await snapshot(media.player)).source).toMatch(/^blob:/);
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(before.time + 0.5);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    await test.info().attach('candidate-source-handoff', { body: JSON.stringify({ before, after: await snapshot(media.player), reads: media.reads, hlsReads: media.hlsReads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('a failed HLS candidate reopens a limited session while the original movie keeps advancing', async ({ page }) => {
  const media = await openSplit(page, false, true, false, { holdHlsOpen: true, failManifest: true });
  try {
    const before = await snapshot(media.player);
    await media.releaseHlsOpen();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_close')).length, { timeout: 10000 }).toBeGreaterThan(0);
    media.failSources(false);
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_open')).length, { timeout: 10000 }).toBeGreaterThanOrEqual(2);
    await expect.poll(async () => (await snapshot(media.player)).source).toMatch(/^blob:/);
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(before.time + 0.5);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    expect((await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish')).toHaveLength(0);
    await test.info().attach('candidate-session-recovery', { body: JSON.stringify({ before, after: await snapshot(media.player), hlsReads: media.hlsReads, opens: await nativeCalls(page, 'cmd_media_hls_open'), closes: await nativeCalls(page, 'cmd_media_hls_close') }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('manual Retry after HLS and repeated direct failures reopens HLS at the selected global position', async ({ page }) => {
  const media = await openSplit(page, false, true, false, { holdHlsOpen: true });
  try {
    media.failSources(true, true);
    await media.releaseHlsOpen();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_close')).length, { timeout: 10000 }).toBeGreaterThan(0);
    // The third source has not been loaded by the original first/next slots.
    // Seeking there reaches actual failed HTTP bodies rather than cached bytes.
    await selectChapter(media.player, 2);
    await expect(media.player.getByRole('alert')).toBeVisible({ timeout: 20000 });
    const opensBeforeRetry = (await nativeCalls(page, 'cmd_media_hls_open')).length;
    media.failSources(false);
    await media.player.getByRole('button', { name: 'Retry', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_open')).length).toBeGreaterThan(opensBeforeRetry);
    await expect.poll(async () => (await snapshot(media.player)).source).toMatch(/^blob:/);
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(seconds * 2 + 0.5);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    expect((await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'finish')).toHaveLength(0);
    await test.info().attach('manual-session-recovery', { body: JSON.stringify({ opensBeforeRetry, after: await snapshot(media.player), opens: await nativeCalls(page, 'cmd_media_hls_open'), hlsReads: media.hlsReads }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('a high bitrate next source with trailing moov prepares twelve playable seconds while current playback has priority', async ({ page }) => {
  const media = await openSplit(page, false, false, false, { sourceMovies: [denseMovie, denseMovie], sourceSeconds: 20 });
  try {
    expect(denseMovie.length).toBeGreaterThan(24 * 1024 * 1024);
    const prepared = media.player.locator('video[data-message-id="71"]');
    await expect.poll(() => prepared.evaluate(element => {
      const video = element as HTMLVideoElement;
      for (let index = 0; index < video.buffered.length; index++) if (video.buffered.start(index) <= 0.01) return video.buffered.end(index);
      return 0;
    }), { timeout: 12000 }).toBeGreaterThanOrEqual(12);
    const current = await snapshot(media.player);
    expect(current.message).toBe('70');
    expect(current.time).toBeGreaterThan(0.5);
    expect(current.time).toBeLessThan(19);
    expect(current.paused).toBe(false);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
    await test.info().attach('high-bitrate-next-buffer', { body: JSON.stringify({ current, bytes: denseMovie.length, nextReads: media.reads.filter(read => read.message === 71) }, null, 2), contentType: 'application/json' });
  } finally { await media.close(); }
});

test('a multi-part HLS open that finishes past fifteen seconds is accepted without closing or retrying', async ({ page }) => {
  const media = await openSplit(page, false, true, false, { holdHlsOpen: true });
  try {
    await media.player.getByRole('button', { name: 'Pause', exact: true }).click();
    await expect.poll(async () => (await snapshot(media.player)).paused).toBe(true);
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_hls_open')).length).toBe(1);
    await media.player.waitForTimeout(15_600);
    await media.releaseHlsOpen();
    await expect.poll(async () => (await snapshot(media.player)).source, { timeout: 10_000 }).toMatch(/^blob:/);
    expect((await nativeCalls(page, 'cmd_media_hls_open')).length).toBe(1);
    expect((await nativeCalls(page, 'cmd_media_hls_close')).filter(call => call.args.sessionId === 'fixture')).toHaveLength(0);
    expect(media.hlsReads).toContain('/media-hls/fixture/index.m3u8');
    await media.player.getByRole('button', { name: 'Play', exact: true }).click();
    const started = (await snapshot(media.player)).time;
    await expect.poll(async () => (await snapshot(media.player)).time).toBeGreaterThan(started + 0.5);
    await expect(media.player.getByRole('alert')).toHaveCount(0);
  } finally { await media.close(); }
});
