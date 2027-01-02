import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Production Dashboard -> separate playback window -> actual Chromium decoding.
// Native player startup is controlled; installed Windows players need acceptance.
let movie: Buffer;
const clipSeconds = 24;
test.beforeAll(() => {
  const scratch = mkdtempSync(join(tmpdir(), 'td-local-player-'));
  try {
    const path = join(scratch, 'scene.mp4');
    execFileSync(process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg', [
      '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=160x120:rate=12',
      '-t', String(clipSeconds), '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '1',
      '-g', '12', '-keyint_min', '12', '-sc_threshold', '0', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', path,
    ], { windowsHide: true });
    movie = readFileSync(path);
  } finally {
    const resolved = realpathSync(scratch);
    if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-local-player-')) throw new Error('Unsafe local-player fixture directory');
    rmSync(resolved, { recursive: true, force: true });
  }
});

const catalog = (language: string) => JSON.parse(readFileSync(new URL('../../src/i18n/locales/' + language + '.json', import.meta.url), 'utf8'));

async function openMovie(page: Page, split = false, language = 'en', missingDurations = false) {
  const name = split ? 'Local handoff split movie.mp4' : 'Local handoff movie.mp4';
  await desktopFixture(page, {
    video: true, settings: { language, viewMode: 'grid' },
    localPlayer: { executable: 'C:/fixture/mpv.exe', holdOpen: true },
    desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name, size: movie.length * (split ? 3 : 1),
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain',
      ...(split ? { split_media: { kind: 'video', caption_message_id: 70, parts: [70, 71, 72].map((message, index) => ({ message_id: message, part_index: index + 1, duration_secs: missingDurations ? null : clipSeconds, size: movie.length, name: 'scene-' + index + '.mp4' })) } } : {}),
    }],
  });
  await page.context().route('http://localhost:14201/stream/**', route => {
    const match = /^bytes=([0-9]+)-([0-9]*)$/.exec(route.request().headers().range ?? '');
    const start = match ? Number(match[1]) : 0;
    const end = match?.[2] ? Math.min(Number(match[2]), movie.length - 1) : movie.length - 1;
    if (start > end || start >= movie.length) return route.fulfill({ status: 416, headers: { 'Content-Range': 'bytes */' + movie.length }, body: '' });
    return route.fulfill({ status: match ? 206 : 200, contentType: 'video/mp4',
      headers: { 'Accept-Ranges': 'bytes', 'Access-Control-Allow-Origin': '*', ...(match ? { 'Content-Range': 'bytes ' + start + '-' + end + '/' + movie.length } : {}) },
      body: movie.subarray(start, end + 1),
    });
  });
  await page.goto('/');
  const card = page.getByRole('group', { name, exact: true });
  await card.click();
  const opened = page.waitForEvent('popup');
  await card.dblclick();
  const player = await opened;
  await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(0.25);
  const text = catalog(language);
  await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
  if (split) {
    await player.getByRole('button', { name: text.player.chapters, exact: true }).click();
    await player.getByRole('menuitemradio').nth(1).click();
    await expect(player.locator('.media-window-header')).toContainText(text.viewer.part.replace('{{current}}', '2').replace('{{total}}', '3'));
  }
  await player.getByRole('button', { name: text.playback.skip_forward, exact: true }).click();
  await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(9.5);
  return { player, text };
}

for (const split of [false, true]) {
  test((split ? 'split' : 'ordinary') + ' online handoff preserves playback while pending and after dispatch until the user pauses', async ({ page }) => {
    const { player, text } = await openMovie(page, split);
    try {
      await player.getByRole('button', { name: text.viewer.play, exact: true }).click();
      await player.getByRole('button', { name: text.player.more, exact: true }).click();
      await player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true }).click();
      await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
      const call = (await nativeCalls(page, 'cmd_media_external_open'))[0];
      expect(call.args.mode).toBe('online');
      expect(call.args.positionSecs).toBeGreaterThan(split ? 33.5 : 9.5);
      expect(call.args.positionSecs).toBeLessThan(split ? 37 : 13);
      expect(call.args.messageIds).toEqual(split ? [70, 71, 72] : [70]);
      expect(call.args.streamMode).toBe('auto');
      expect(call.args.durations).toEqual(split ? [clipSeconds, clipSeconds, clipSeconds] : undefined);
      await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(false);
      await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
      await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(false);
      await expect(player.getByRole('menu', { name: text.player.more, exact: true })).toHaveCount(0);
      // A completed online handoff is reported in the player, not inside the closed menu.
      await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off);
      await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
      await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
    } finally { if (!player.isClosed()) await player.close(); }
  });
}

test('missing Telegram durations are dynamically probed and passed with the current part and local resume position', async ({ page }) => {
  const { player, text } = await openMovie(page, true, 'en', true);
  try {
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const args = (await nativeCalls(page, 'cmd_media_external_open'))[0].args;
    expect(args.durations).toEqual([clipSeconds, clipSeconds, clipSeconds]);
    expect(args.currentPart).toBe(1);
    expect(args.partPositionSecs).toBeGreaterThan(9.5);
    expect(args.positionSecs).toBeCloseTo(clipSeconds + args.partPositionSecs, 2);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('split handoff inside the last part says only the target part was opened and names the manual next-part entry', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    await player.getByRole('button', { name: text.player.chapters, exact: true }).click();
    await player.getByRole('menuitemradio').nth(2).click();
    await expect(player.locator('.media-window-header')).toContainText(text.viewer.part.replace('{{current}}', '3').replace('{{total}}', '3'));
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const call = (await nativeCalls(page, 'cmd_media_external_open'))[0];
    expect(call.args.messageIds).toEqual([70, 71, 72]);
    expect(call.args.positionSecs).toBeCloseTo(clipSeconds * 2, 1);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    const partOnly = text.viewer.local_player_part_only.replace('{{part}}', '3').replace('{{total}}', '3');
    await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off + ' ' + partOnly);
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
    await expect(player.getByRole('menu', { name: text.player.more, exact: true })).toHaveCount(0);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('split player menu offers local and full playback without an external HLS entry', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await expect(player.getByRole('menuitem', { name: /HLS/i })).toHaveCount(0);
    await expect(player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true })).toBeVisible();
    await expect(player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true })).toBeVisible();
    expect(await nativeCalls(page, 'cmd_media_external_open')).toHaveLength(0);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('ordinary single-file handoff does not offer the split-only HLS compatibility entry', async ({ page }) => {
  const { player, text } = await openMovie(page, false);
  try {
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await expect(player.getByRole('menu', { name: text.player.more, exact: true })).toBeVisible();
    await expect(player.getByRole('menuitem', { name: /HLS/i })).toHaveCount(0);
    await expect(player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true })).toHaveCount(0);
    await expect(player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true })).toBeVisible();
  } finally { if (!player.isClosed()) await player.close(); }
});

for (const language of ['en', 'zh-CN']) {
  test(language + ' local-player startup error keeps the paused position and gives a localized reason without leaking the capability URL', async ({ page }) => {
    const { player, text } = await openMovie(page, true, language);
    try {
      const before = await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime);
      await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = { stage: 'validate', code: 'PLAYER_PATH_INVALID', detail: 'http://localhost:14201/stream/9/70?token=secret-capability' }; });
      await player.getByRole('button', { name: text.player.more, exact: true }).click();
      await player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true }).click();
      await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
      await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
      await expect(player.getByText(text.viewer.local_player_path_invalid, { exact: true })).toBeVisible();
      await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
      expect(await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeCloseTo(before, 1);
      await expect(player.locator('body')).not.toContainText('secret-capability');
      await expect(player.getByRole('menuitem', { name: text.viewer.choose_local_player, exact: true })).toBeEnabled();
    } finally { if (!player.isClosed()) await player.close(); }
  });
}

test('failed local-player handoff leaves active playback advancing at its original position', async ({ page }) => {
  const { player, text } = await openMovie(page);
  try {
    await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = { stage: 'prepare', code: 'STREAM_UNAVAILABLE' }; });
    await player.getByRole('button', { name: text.viewer.play, exact: true }).click();
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const before = await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.getByText(text.viewer.local_player_stream_unavailable, { exact: true })).toBeVisible();
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(false);
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(before + 0.3);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('download and selected-player opening is an explicit cancellable action that preserves internal playback', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    const before = await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime);
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: 'Download, combine and play', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const call = (await nativeCalls(page, 'cmd_media_external_open'))[0];
    expect(call.args.mode).toBe('download-player');
    expect(call.args.executable).toBe('C:/fixture/mpv.exe');
    expect(call.args.requestId).toEqual(expect.any(String));
    await page.evaluate(requestId => (window as any).__desktopTest.emit('media-external-progress', { ownerId: '202', requestId, stage: 'download', partIndex: 1, partCount: 3 }), call.args.requestId);
    const downloading = text.viewer.local_prepare_download.replace('{{current}}', '2').replace('{{total}}', '3');
    await expect(player.getByText(downloading, { exact: true })).toHaveCount(0);
    await page.evaluate(requestId => (window as any).__desktopTest.emit('media-external-progress', { ownerId: '101', requestId, stage: 'download', partIndex: 1, partCount: 3 }), call.args.requestId);
    await expect(player.getByText(downloading, { exact: true })).toBeVisible();
    await player.getByRole('menuitem', { name: text.viewer.cancel_local_prepare, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_cancel')).length).toBe(1);
    expect((await nativeCalls(page, 'cmd_media_external_cancel'))[0].args.requestId).toBe(call.args.requestId);
    await expect(player.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true })).toBeEnabled();
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
    expect(await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeCloseTo(before, 1);
    await expect(player.getByRole('menu', { name: text.player.more, exact: true })).toBeVisible();
  } finally { if (!player.isClosed()) await player.close(); }
});

test('ordinary download opens the default player and reports the requested resume position', async ({ page }) => {
  const { player, text } = await openMovie(page);
  try {
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.download_open_default, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const call = (await nativeCalls(page, 'cmd_media_external_open'))[0];
    expect(call.args).toMatchObject({ mode: 'download', executable: null, messageIds: [70] });
    expect(call.args.positionSecs).toBeGreaterThan(9.5);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.locator('.media-handoff-note')).toContainText(text.viewer.local_player_handed_off);
  } finally { if (!player.isClosed()) await player.close(); }
});

for (const example of [
  { language: 'en', code: 'PLAYER_NOT_SELECTED', key: 'local_player_not_selected', executable: undefined },
  { language: 'zh-CN', code: 'PLAYER_PATH_INVALID', key: 'local_player_path_invalid', executable: 'C:/fixture/stale-mpv.exe' },
]) {
  test(example.language + ' Drive right-click local-player failure shows the specific reason and keeps browsing available', async ({ page }) => {
    const text = catalog(example.language);
    const name = 'Right-click playback movie.mp4';
    await desktopFixture(page, { settings: { language: example.language },
      localPlayer: { executable: example.executable, error: { stage: 'validate', code: example.code } },
      desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name, size: movie.length,
        file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }],
    });
    await page.goto('/');
    await expect(page.locator('html')).toHaveAttribute('lang', example.language);
    const file = page.getByRole('group', { name, exact: true });
    await expect(file).toBeVisible();
    await page.evaluate(code => { (window as any).__desktopTest.localPlayer.error = {
      stage: 'validate', code, detail: 'http://localhost:14201/stream/9/70?token=private-right-click-capability',
    }; }, example.code);
    await file.click({ button: 'right' });
    await page.locator('.quiet-menu').getByRole('button', { name: text.viewer.use_local_player, exact: true }).click();
    await expect(page.getByText(text.viewer[example.key], { exact: true })).toBeVisible();
    const call = (await nativeCalls(page, 'cmd_media_external_open')).at(-1);
    expect(call?.args).toMatchObject({ ownerId: '101', folderId: 9, messageIds: [70], mode: 'online' });
    expect(page.context().pages()).toHaveLength(1);
    await expect(page.locator('body')).not.toContainText('private-right-click-capability');
    await page.keyboard.press('Escape');
    await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
    await expect(file).toBeVisible();
    await expect(page.getByRole('button', { name: text.common.recents, exact: true })).toBeEnabled();
  });
}

test('Drive right-click local-player handoff keeps the selected file folder and split order without creating an internal popup', async ({ page }) => {
  const name = 'Right-click split movie.mp4';
  await desktopFixture(page, { localPlayer: { executable: 'C:/fixture/mpv.exe' },
    desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name, size: movie.length * 3,
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain',
      split_media: { kind: 'video', caption_message_id: 70, parts: [70, 71, 72].map((message, index) => ({
        message_id: message, part_index: index + 1, duration_secs: clipSeconds, size: movie.length, name: 'scene-' + index + '.mp4',
      })) },
    }],
  });
  await page.goto('/');
  await page.getByRole('group', { name, exact: true }).click({ button: 'right' });
  await page.locator('.quiet-menu').getByRole('button', { name: 'Use local player', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
  expect((await nativeCalls(page, 'cmd_media_external_open'))[0].args).toMatchObject({
    ownerId: '101', folderId: 9, messageIds: [70, 71, 72], executable: 'C:/fixture/mpv.exe', mode: 'online', streamMode: 'auto',
  });
  await expect(page.getByText('Handed to the player', { exact: true })).toBeVisible();
  expect(page.context().pages()).toHaveLength(1);
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Recents', exact: true }).click();
  await expect(page.getByRole('group', { name, exact: true })).toBeVisible();
});

test('Drive right-click split menu and full-movie panel omit external HLS', async ({ page }) => {
  const splitName = 'Right-click split HLS movie.mp4';
  await desktopFixture(page, { localPlayer: { executable: 'C:/fixture/mpv.exe' },
    desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: splitName, size: movie.length * 3,
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain',
      split_media: { kind: 'video', caption_message_id: 70, parts: [70, 71, 72].map((message, index) => ({
        message_id: message, part_index: index + 1, duration_secs: clipSeconds, size: movie.length, name: 'scene-' + index + '.mp4',
      })) },
    }],
  });
  await page.goto('/');
  const split = page.getByRole('group', { name: splitName, exact: true });
  await split.click({ button: 'right' });
  await expect(page.locator('.quiet-menu').getByRole('button', { name: 'Use local player', exact: true })).toBeVisible();
  await expect(page.locator('.quiet-menu').getByRole('button', { name: /HLS/i })).toHaveCount(0);
  await page.locator('.quiet-menu').getByRole('button', { name: 'Play full movie in local player', exact: true }).click();
  const panel = page.getByRole('dialog', { name: 'Play full movie in local player', exact: true });
  await expect(panel).toBeVisible();
  await expect(panel.getByRole('button', { name: /HLS/i })).toHaveCount(0);
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
  expect((await nativeCalls(page, 'cmd_media_external_open'))[0].args).toMatchObject({
    ownerId: '101', folderId: 9, messageIds: [70, 71, 72], executable: 'C:/fixture/mpv.exe', mode: 'online', streamMode: 'full',
  });
  await expect(page.getByText('Handed to the player', { exact: true })).toBeVisible();
  expect(page.context().pages()).toHaveLength(1);
});

test('explicit full-movie handoff sends full mode with the captured global position and reports one appended movie', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const call = (await nativeCalls(page, 'cmd_media_external_open'))[0];
    expect(call.args).toMatchObject({ mode: 'online', streamMode: 'full', messageIds: [70, 71, 72], executable: 'C:/fixture/mpv.exe' });
    expect(call.args.positionSecs).toBeGreaterThan(33.5);
    expect(call.args.positionSecs).toBeLessThan(37);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off);
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
    await expect(player.getByRole('menu', { name: text.player.more, exact: true })).toHaveCount(0);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('full-movie preparation shows localized per-part progress only for the active account and request, and can be cancelled', async ({ page }) => {
  const { player, text } = await openMovie(page, true, 'zh-CN');
  try {
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    const call = (await nativeCalls(page, 'cmd_media_external_open'))[0];
    await expect(player.getByText(text.viewer.local_prepare_full, { exact: true })).toBeVisible();
    await expect(player.getByRole('menuitem', { name: text.viewer.cancel_local_prepare, exact: true })).toBeVisible();
    const reading = text.viewer.local_prepare_full_part.replace('{{current}}', '2').replace('{{total}}', '3');
    await page.evaluate(requestId => (window as any).__desktopTest.emit('media-external-progress', { ownerId: '202', requestId, stage: 'prepare', partIndex: 1, partCount: 3 }), call.args.requestId);
    await expect(player.getByText(reading, { exact: true })).toHaveCount(0);
    await page.evaluate(requestId => (window as any).__desktopTest.emit('media-external-progress', { ownerId: '101', requestId, stage: 'prepare', partIndex: 1, partCount: 3 }), call.args.requestId);
    await expect(player.getByText(reading, { exact: true })).toBeVisible();
    await player.getByRole('menuitem', { name: text.viewer.cancel_local_prepare, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_cancel')).length).toBe(1);
    expect((await nativeCalls(page, 'cmd_media_external_cancel'))[0].args.requestId).toBe(call.args.requestId);
    await expect(player.getByText(text.viewer.local_player_cancelled, { exact: true })).toBeVisible();
    await expect(player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true })).toBeEnabled();
    await expect(player.getByRole('menuitem', { name: text.viewer.local_player_play_parts, exact: true })).toHaveCount(0);
    await expect(player.getByRole('menu', { name: text.player.more, exact: true })).toBeVisible();
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('full-movie timeout can be retried with a fresh request', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = { stage: 'prepare', code: 'VIRTUAL_TIMEOUT' }; });
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.getByText(text.viewer.virtual_timeout, { exact: true })).toBeVisible();
    const retry = player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true });
    await expect(retry).toBeEnabled();
    await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = null; });
    await retry.click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(2);
    const [first, second] = await nativeCalls(page, 'cmd_media_external_open');
    expect(second.args.streamMode).toBe('full');
    expect(second.args.requestId).not.toBe(first.args.requestId);
    await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('incompatible full movie shows the localized reason and opens the remaining playlist', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = { stage: 'prepare', code: 'VIRTUAL_TRACKS_UNSUPPORTED' }; });
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.getByText(text.viewer.virtual_tracks_unsupported, { exact: true })).toBeVisible();
    await expect(player.getByRole('menuitem', { name: text.viewer.download_merge_play, exact: true })).toHaveCount(1);
    const fallback = player.getByRole('menuitem', { name: text.viewer.local_player_play_parts, exact: true });
    await expect(fallback).toBeVisible();
    await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = null; });
    await fallback.click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(2);
    const [first, second] = await nativeCalls(page, 'cmd_media_external_open');
    expect(first.args.streamMode).toBe('full');
    expect(second.args).toMatchObject({ mode: 'online', streamMode: 'auto', messageIds: [70, 71, 72] });
    expect(second.args.positionSecs).toBeGreaterThan(33.5);
    expect(second.args.requestId).not.toBe(first.args.requestId);
    await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off);
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('full-movie structure failure can download and combine with the chosen player and captured position', async ({ page }) => {
  const { player, text } = await openMovie(page, true);
  try {
    await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = { stage: 'prepare', code: 'VIRTUAL_STRUCTURE_UNSUPPORTED' }; });
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await player.getByRole('menuitem', { name: text.viewer.open_full_movie, exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.getByText(text.viewer.virtual_structure_unsupported, { exact: true })).toBeVisible();
    await page.evaluate(() => {
      (window as any).__desktopTest.localPlayer.error = null;
      (window as any).__desktopTest.localPlayer.holdOpen = true;
    });
    const fallback = player.getByRole('menuitem', { name: 'Download, combine and play', exact: true });
    await expect(fallback).toHaveCount(1);
    await fallback.click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(2);
    const [first, second] = await nativeCalls(page, 'cmd_media_external_open');
    expect(second.args).toMatchObject({ mode: 'download-player', executable: 'C:/fixture/mpv.exe', messageIds: [70, 71, 72] });
    expect(second.args.positionSecs).toBeCloseTo(first.args.positionSecs, 1);
    expect(second.args.requestId).not.toBe(first.args.requestId);
    await page.evaluate(requestId => (window as any).__desktopTest.emit('media-external-progress', { ownerId: '101', requestId, stage: 'merge' }), second.args.requestId);
    await expect(player.getByText(text.viewer.local_prepare_merge, { exact: true })).toBeVisible();
    await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
    await expect(player.locator('.media-handoff-note')).toHaveText(text.viewer.local_player_handed_off);
    await expect(player.getByText(text.viewer.local_player_default_position, { exact: true })).toHaveCount(0);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('Drive right-click full-movie panel shows progress, cancels, and offers direct and download recovery', async ({ page }) => {
  const text = catalog('zh-CN');
  const fullMovieLabel = '用本地播放器播放全片';
  const name = 'Right-click full movie.mp4';
  await desktopFixture(page, { settings: { language: 'zh-CN' }, localPlayer: { executable: 'C:/fixture/mpv.exe', holdOpen: true },
    desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name, size: movie.length * 3,
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain',
      split_media: { kind: 'video', caption_message_id: 70, parts: [70, 71, 72].map((message, index) => ({
        message_id: message, part_index: index + 1, duration_secs: clipSeconds, size: movie.length, name: 'scene-' + index + '.mp4',
      })) },
    }],
  });
  await page.goto('/');
  const file = page.getByRole('group', { name, exact: true });
  await file.click({ button: 'right' });
  await page.locator('.quiet-menu').getByRole('button', { name: fullMovieLabel, exact: true }).click();
  const panel = page.getByRole('dialog', { name: fullMovieLabel, exact: true });
  await expect(panel).toBeVisible();
  expect(page.context().pages()).toHaveLength(1);
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(1);
  const first = (await nativeCalls(page, 'cmd_media_external_open'))[0];
  expect(first.args).toMatchObject({ ownerId: '101', folderId: 9, messageIds: [70, 71, 72], executable: 'C:/fixture/mpv.exe', mode: 'online', streamMode: 'full' });
  await expect(panel.getByText(text.viewer.local_prepare_full, { exact: true })).toBeVisible();
  const reading = text.viewer.local_prepare_full_part.replace('{{current}}', '3').replace('{{total}}', '3');
  await page.evaluate(requestId => (window as any).__desktopTest.emit('media-external-progress', { ownerId: '101', requestId, stage: 'prepare', partIndex: 2, partCount: 3 }), first.args.requestId);
  await expect(panel.getByText(reading, { exact: true })).toBeVisible();
  await panel.getByRole('button', { name: text.viewer.cancel_local_prepare, exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_cancel')).length).toBe(1);
  await expect(panel.getByText(text.viewer.local_player_cancelled, { exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: text.viewer.open_full_movie, exact: true })).toBeEnabled();
  await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = { stage: 'prepare', code: 'VIRTUAL_CODEC_UNSUPPORTED' }; });
  await panel.getByRole('button', { name: text.viewer.open_full_movie, exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(2);
  await page.evaluate(() => (window as any).__desktopTest.localPlayer.releaseOpen());
  await expect(panel.getByText(text.viewer.virtual_codec_unsupported, { exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: text.viewer.local_player_play_parts, exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: text.viewer.download_merge_play, exact: true })).toBeVisible();
  await page.evaluate(() => { (window as any).__desktopTest.localPlayer.error = null; });
  await panel.getByRole('button', { name: text.viewer.local_player_play_parts, exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_external_open')).length).toBe(3);
  const calls = await nativeCalls(page, 'cmd_media_external_open');
  expect(calls[2].args).toMatchObject({ ownerId: '101', folderId: 9, messageIds: [70, 71, 72], mode: 'online', streamMode: 'auto' });
  await expect(panel.getByText(text.viewer.local_player_handed_off, { exact: true })).toBeVisible();
  await panel.getByRole('button', { name: text.common.close, exact: true }).click();
  await expect(panel).toHaveCount(0);
});

test('Drive right-click offers the full-movie entry only for split movies', async ({ page }) => {
  const name = 'Right-click ordinary movie.mp4';
  await desktopFixture(page, { localPlayer: { executable: 'C:/fixture/mpv.exe' },
    desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name, size: movie.length,
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }],
  });
  await page.goto('/');
  await page.getByRole('group', { name, exact: true }).click({ button: 'right' });
  const menu = page.locator('.quiet-menu');
  await expect(menu.getByRole('button', { name: 'Use local player', exact: true })).toBeVisible();
  await expect(menu.getByRole('button', { name: 'Play full movie in local player', exact: true })).toHaveCount(0);
  await expect(menu.getByRole('button', { name: 'Open in HLS compatibility mode', exact: true })).toHaveCount(0);
});
