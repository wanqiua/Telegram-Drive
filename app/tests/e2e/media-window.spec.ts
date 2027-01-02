import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Real browser media decoding and a real separate window; Telegram/IPC is controlled.
async function mediaFixture(page: Page, split = false, holdPlaybackSave = false, clipSeconds = 3) {
  const scratch = mkdtempSync(join(tmpdir(), 'td-media-window-'));
  try {
    const path = join(scratch, 'clip.mp4');
    const ffmpeg = process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg';
    execFileSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=160x120:rate=24', '-t', String(clipSeconds), '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', path], { windowsHide: true });
    const bytes = readFileSync(path);
    await desktopFixture(page, { desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'Movie.mp4', size: bytes.length * (split ? 3 : 1), file_ext: 'mp4', encryption_state: 'plain',
      ...(split ? { split_media: { kind: 'video', caption_message_id: 70, parts: [70, 71, 72].map((id, index) => ({ message_id: id, part_index: index + 1, size: bytes.length, duration_secs: clipSeconds, name: 'clip.mp4' })) } } : {}),
    }], holdPlaybackSave });
    await page.context().route('http://localhost:14201/stream/**', route => {
      const match = /^bytes=(\d+)-(\d*)$/.exec(route.request().headers().range ?? '');
      const start = match ? Number(match[1]) : 0;
      const end = match?.[2] ? Math.min(Number(match[2]), bytes.length - 1) : bytes.length - 1;
      return route.fulfill({ status: match ? 206 : 200, contentType: 'video/mp4', headers: { 'Accept-Ranges': 'bytes', 'Access-Control-Allow-Origin': '*', ...(match ? { 'Content-Range': `bytes ${start}-${end}/${bytes.length}` } : {}) }, body: bytes.subarray(start, end + 1) });
    });
  } finally { rmSync(scratch, { recursive: true, force: true }); }
  await page.goto('/');
}

async function nativeWindowFixture(page: Page, pauseBeforeClose = true) {
  // Real Dashboard -> compiled NativeMediaWindow entry -> decoding in a second
  // browser window. Only Tauri window/IPC and native persistence are controlled.
  // This checks save-before-destroy ordering, not Windows frame or disk durability.
  await page.addInitScript(() => { Object.assign(window, { isTauri: true }); });
  await mediaFixture(page, false, true, 12);
  await page.evaluate(() => {
    const current = window as any;
    const native = current.__TAURI_INTERNALS__;
    const invoke = native.invoke;
    const state = { request: null, closeRequestedAt: 0, destroyedAt: 0, savedPositionAtDestroy: null, completedSavesAtDestroy: 0, completedSaves: [] as Array<{ positionMs: number; completedAt: number }> };
    current.__nativeWindowTest = state;
    native.invoke = async (command: string, args: any = {}) => {
      if (command === 'cmd_media_window_open') {
        current.__desktopTest.calls.push({ command, args });
        state.request = structuredClone(args.request);
        // The test attaches host initialization before the compiled player loads,
        // matching Tauri's pre-navigation script injection.
        window.open('about:blank', 'native-media-window-fixture', 'popup,width=1000,height=720');
        return;
      }
      const result = await invoke(command, args);
      if (command === 'cmd_playback_mutate' && args.mutation.type === 'progress') state.completedSaves.push({ positionMs: args.mutation.positionMs, completedAt: Date.now() });
      return result;
    };
  });
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  const opened = page.waitForEvent('popup');
  await card.dblclick();
  const player = await opened;
  await player.addInitScript(() => {
    if (!window.opener) throw new Error('Native window fixture requires its Drive opener');
    const drive = window.opener as any;
    const native = drive.__TAURI_INTERNALS__;
    const state = drive.__nativeWindowTest;
    Object.assign(window, {
      isTauri: true,
      __TAURI_OS_PLUGIN_INTERNALS__: drive.__TAURI_OS_PLUGIN_INTERNALS__,
      __TAURI_EVENT_PLUGIN_INTERNALS__: drive.__TAURI_EVENT_PLUGIN_INTERNALS__,
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: 'media-player' }, currentWebview: { label: 'media-player' } },
        transformCallback: (callback: (value: unknown) => void) => native.transformCallback(callback),
        unregisterCallback: (id: number) => native.unregisterCallback(id),
        convertFileSrc: (path: string) => path,
        invoke: async (command: string, args: any = {}) => {
          if (command === 'cmd_media_window_snapshot') return structuredClone(state.request);
          if (command === 'plugin:window|is_decorated' || command === 'plugin:window|is_maximized' || command === 'plugin:window|is_always_on_top') return false;
          if (command === 'plugin:window|close') { drive.__desktopTest.emit('tauri://close-requested', null); return; }
          if (command === 'plugin:window|destroy') {
            state.destroyedAt = Date.now();
            state.savedPositionAtDestroy = JSON.parse(drive.sessionStorage.getItem('fixture-playback-101') || 'null')?.items?.[0]?.positionMs ?? null;
            state.completedSavesAtDestroy = state.completedSaves.length;
            window.close();
            return;
          }
          return native.invoke(command, args);
        },
      },
    });
  });
  await player.goto(new URL('/?media-player', page.url()).toString());
  await expect(player).toHaveURL(/\?media-player$/);
  await test.info().attach('native-window-host', { contentType: 'application/json', body: JSON.stringify(await player.evaluate(() => {
    const current = window as any;
    return { isTauri: current.isTauri, metadata: current.__TAURI_INTERNALS__?.metadata, labels: Array.from(document.querySelectorAll('.media-window-actions button')).map(button => button.getAttribute('aria-label')) };
  })) });
  await expect(player.getByRole('button', { name: 'Minimize player', exact: true })).toHaveCount(1);
  await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(0.5);
  if (pauseBeforeClose) await player.getByRole('button', { name: 'Pause', exact: true }).click();
  const positionMs = await player.locator('video:visible').first().evaluate(element => Math.round((element as HTMLVideoElement).currentTime * 1000));
  return { player, positionMs };
}

test('an inventory deletion update removes a file from the open folder', async ({ page }) => {
  await desktopFixture(page, { desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'Movie.mp4', size: 1024, file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain' }] });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  const file = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await expect(file).toBeVisible();
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.remoteFiles = [];
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  await expect(page.getByRole('group', { name: 'Movie.mp4', exact: true })).toHaveCount(0);
});

test('video click selects and double-click opens separately while Drive stays usable', async ({ page }) => {
  await mediaFixture(page);
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  await expect(card).toHaveClass(/bg-app-selected/);
  expect(page.context().pages()).toHaveLength(1);
  const popupPromise = page.waitForEvent('popup');
  await card.dblclick();
  const popup = await popupPromise;
  await expect.poll(() => popup.locator('video').first().evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(0);
  await expect(page.getByRole('dialog', { name: 'Movie.mp4', exact: true })).toHaveCount(0);
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Photos', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Recents', exact: true }).click();
  await page.getByRole('group', { name: 'Movie.mp4', exact: true }).dblclick();
  expect(page.context().pages()).toHaveLength(2);
  await popup.getByRole('button', { name: 'Close media player', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(async () => (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'progress').length).toBeGreaterThan(0);
});

test('native desktop host opens media through its window API on an HTTP origin', async ({ page }) => {
  // The native host/IPC is controlled; actual Windows decorations are a separate
  // installed-app check. This real Dashboard journey catches URL-based host guesses.
  await page.addInitScript(() => { Object.assign(window, { isTauri: true }); });
  await mediaFixture(page);
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  await card.dblclick();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_window_open')).length).toBe(1);
  const [opened] = await nativeCalls(page, 'cmd_media_window_open');
  expect(opened.args.request).toMatchObject({ ownerId: '101', activeFolderId: 9, file: { id: 70, name: 'Movie.mp4' } });
  expect(page.context().pages()).toHaveLength(1);
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Photos', exact: true })).toBeVisible();
});

test('split video advances automatically, seeks between parts and keeps global history', async ({ page }) => {
  await mediaFixture(page, true);
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  const popupPromise = page.waitForEvent('popup');
  await card.dblclick();
  const popup = await popupPromise;
  await expect(popup.locator('.media-window-header')).toContainText('Part 2 / 3', { timeout: 15_000 });
  await popup.getByRole('button', { name: 'Pause', exact: true }).click();
  await popup.getByRole('button', { name: 'Chapters', exact: true }).click();
  await popup.getByRole('menuitemradio', { name: /Chapter 3/ }).click();
  await expect(popup.locator('.media-window-header')).toContainText('Part 3 / 3');
  await expect.poll(() => popup.locator('video').first().evaluate(video => (video as HTMLVideoElement).paused)).toBe(true);
  await popup.getByRole('button', { name: 'Close media player', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'progress').at(-1)?.args.mutation.positionMs ?? 0).toBeGreaterThanOrEqual(6000);
});

test('browser fullscreen hides window actions and restores one close action on exit', async ({ page }) => {
  await mediaFixture(page);
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  const opened = page.waitForEvent('popup');
  await card.dblclick();
  const popup = await opened;
  try {
    const close = popup.getByRole('button', { name: 'Close media player', exact: true });
    await expect(close).toHaveCount(1);
    await expect(popup.getByRole('button', { name: 'Minimize player', exact: true })).toHaveCount(0);
    await expect(popup.getByRole('button', { name: 'Maximize player', exact: true })).toHaveCount(0);
    await popup.getByRole('button', { name: 'Enter fullscreen', exact: true }).click();
    await expect.poll(() => popup.evaluate(() => Boolean(document.fullscreenElement))).toBe(true);
    await expect(popup.getByRole('navigation', { name: 'Window controls', exact: true })).toBeHidden();
    await expect(close).toBeHidden();
    await popup.keyboard.press('Escape');
    await expect.poll(() => popup.evaluate(() => Boolean(document.fullscreenElement))).toBe(false);
    expect(popup.isClosed()).toBe(false);
    await expect(close).toHaveCount(1); await expect(close).toBeVisible();
    await close.click();
    await expect.poll(() => popup.isClosed()).toBe(true);
  } finally { if (!popup.isClosed()) await popup.close(); }
});

test('invalid video shows recovery actions instead of an endless spinner', async ({ page }) => {
  await mediaFixture(page);
  await page.context().route('http://localhost:14201/stream/**', route => route.fulfill({ status: 200, contentType: 'video/mp4', body: 'invalid media' }));
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  const popupPromise = page.waitForEvent('popup');
  await card.dblclick();
  const popup = await popupPromise;
  await expect(popup.getByRole('alert')).toBeVisible();
  await expect(popup.getByRole('button', { name: 'Retry', exact: true })).toBeVisible();
  await popup.getByRole('button', { name: 'More playback options', exact: true }).click();
  await expect(popup.getByRole('menuitem', { name: 'Use local player', exact: true })).toBeVisible();
});

test('player closes while its playback progress save is pending', async ({ page }) => {
  await mediaFixture(page, false, true);
  const card = page.getByRole('group', { name: 'Movie.mp4', exact: true });
  await card.click();
  const popupPromise = page.waitForEvent('popup');
  await card.dblclick();
  const popup = await popupPromise;
  await expect.poll(() => popup.locator('video').first().evaluate(video => (video as HTMLVideoElement).currentTime)).toBeGreaterThan(0);
  await popup.getByRole('button', { name: 'Close media player', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await page.evaluate(() => (window as any).__desktopTest.releasePlaybackSave());
});

for (const closeFrom of ['player button', 'OS request'] as const) {
  test('native ' + closeFrom + ' waits for final save before destroying its window', async ({ page }) => {
    const { player, positionMs } = await nativeWindowFixture(page);
    try {
      await page.evaluate(() => { (window as any).__nativeWindowTest.closeRequestedAt = Date.now(); });
      if (closeFrom === 'player button') await player.getByRole('button', { name: 'Close media player', exact: true }).click();
      else await player.evaluate(() => (window as any).__TAURI_INTERNALS__.invoke('plugin:window|close', { label: 'media-player' }));
      // History serializes writes per account. An earlier progress save may
      // own the held IPC, so the final position can reach IPC only after release.
      await expect.poll(async () => (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'progress').length).toBeGreaterThan(0);
      await test.info().attach('pending-native-progress', { contentType: 'application/json', body: JSON.stringify({ expectedPositionMs: positionMs, calls: await nativeCalls(page, 'cmd_playback_mutate') }) });
      // A real elapsed interval proves the window is held for the actual IPC
      // acknowledgement, not merely a synchronously issued save invocation.
      await page.waitForTimeout(300);
      expect(player.isClosed()).toBe(false);
      expect(await page.evaluate(() => (window as any).__nativeWindowTest.destroyedAt)).toBe(0);
      await page.evaluate(() => (window as any).__desktopTest.releasePlaybackSave());
      await expect.poll(() => player.isClosed()).toBe(true);
      const outcome = await page.evaluate(() => (window as any).__nativeWindowTest);
      expect(outcome.savedPositionAtDestroy).toBeGreaterThanOrEqual(positionMs);
      expect(outcome.completedSavesAtDestroy).toBeGreaterThan(0);
      expect(outcome.completedSaves.some((save: { completedAt: number }) => save.completedAt <= outcome.destroyedAt)).toBe(true);
    } finally { if (!player.isClosed()) await player.close(); }
  });
}

test('native OS close pauses playing media while its final save is pending', async ({ page }) => {
  const { player, positionMs } = await nativeWindowFixture(page, false);
  try {
    await player.evaluate(() => (window as any).__TAURI_INTERNALS__.invoke('plugin:window|close', { label: 'media-player' }));
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
    const stoppedAt = await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime);
    await page.waitForTimeout(300);
    expect(player.isClosed()).toBe(false);
    expect(await player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeCloseTo(stoppedAt, 2);
    await page.evaluate(() => (window as any).__desktopTest.releasePlaybackSave());
    await expect.poll(() => player.isClosed()).toBe(true);
    const outcome = await page.evaluate(() => (window as any).__nativeWindowTest);
    expect(outcome.savedPositionAtDestroy).toBeGreaterThanOrEqual(positionMs);
    expect(outcome.savedPositionAtDestroy).toBeGreaterThanOrEqual(Math.floor(stoppedAt * 1000) - 20);
  } finally { if (!player.isClosed()) await player.close(); }
});

test('native player close stays bounded when its final save never settles', async ({ page }) => {
  const { player } = await nativeWindowFixture(page);
  try {
    await page.evaluate(() => { (window as any).__nativeWindowTest.closeRequestedAt = Date.now(); });
    await player.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect.poll(() => player.isClosed(), { timeout: 4000 }).toBe(true);
    const outcome = await page.evaluate(() => (window as any).__nativeWindowTest);
    const elapsed = outcome.destroyedAt - outcome.closeRequestedAt;
    expect(elapsed).toBeGreaterThanOrEqual(1800);
    expect(elapsed).toBeLessThan(3500);
    expect(outcome.completedSavesAtDestroy).toBe(0);
    await page.evaluate(() => (window as any).__desktopTest.releasePlaybackSave());
  } finally { if (!player.isClosed()) await player.close(); }
});
