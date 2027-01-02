import { expect, test, type Locator, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { desktopFixture } from './desktop-fixture';

// Production Dashboard -> actual popup -> real FFmpeg video/Chromium decoding.
// Only the native/Telegram boundary is controlled. These journeys do not prove
// installed WebView window controls, real Telegram delivery or native codecs.
const clipSeconds = 20;
let movie: Buffer;
test.beforeAll(() => {
  const scratch = mkdtempSync(join(tmpdir(), 'td-player-interface-'));
  try {
    const filename = join(scratch, 'scene.mp4');
    execFileSync(process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg', [
      '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=12',
      '-t', String(clipSeconds), '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '1',
      '-g', '12', '-keyint_min', '12', '-sc_threshold', '0', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', filename,
    ], { windowsHide: true });
    movie = readFileSync(filename);
  } finally {
    const resolved = realpathSync(scratch);
    if (dirname(resolved).toLowerCase() !== realpathSync(tmpdir()).toLowerCase() || !basename(resolved).startsWith('td-player-interface-')) throw new Error('Unsafe interface fixture directory');
    rmSync(resolved, { recursive: true, force: true });
  }
});

function catalog(language: string) {
  return JSON.parse(readFileSync(new URL('../../src/i18n/locales/' + language + '.json', import.meta.url), 'utf8'));
}

async function openPlayer(page: Page, language: string, name: string, split = false) {
  await desktopFixture(page, {
    video: true, settings: { language, viewMode: 'grid' }, desktopFiles: [{
      id: 70, key: '9:70', folder_id: 9, name, size: movie.length * (split ? 3 : 1),
      file_ext: 'mp4', mime_type: 'video/mp4', type: 'file', encryption_state: 'plain',
      ...(split ? { split_media: { kind: 'video', caption_message_id: 70, parts: [70, 71, 72].map((message, index) => ({ message_id: message, part_index: index + 1, duration_secs: clipSeconds, size: movie.length, name: 'scene-' + index + '.mp4' })) } } : {}),
    }],
  });
  await page.context().route('http://localhost:14201/stream/**', route => {
    const match = /^bytes=([0-9]+)-([0-9]*)$/.exec(route.request().headers().range ?? '');
    const start = match ? Number(match[1]) : 0;
    const end = match?.[2] ? Math.min(Number(match[2]), movie.length - 1) : movie.length - 1;
    if (start > end || start >= movie.length) return route.fulfill({ status: 416, headers: { 'Content-Range': 'bytes */' + movie.length }, body: '' });
    return route.fulfill({
      status: match ? 206 : 200, contentType: 'video/mp4',
      headers: { 'Accept-Ranges': 'bytes', 'Access-Control-Allow-Origin': '*', 'Access-Control-Expose-Headers': 'Content-Range, Content-Length', ...(match ? { 'Content-Range': 'bytes ' + start + '-' + end + '/' + movie.length } : {}) },
      body: movie.subarray(start, end + 1),
    });
  });
  await page.goto('/');
  await expect(page.locator('html')).toHaveAttribute('lang', language);
  const card = page.getByRole('group', { name, exact: true });
  await card.click();
  const opened = page.waitForEvent('popup');
  await card.dblclick();
  const player = await opened;
  await expect(player.locator('html')).toHaveAttribute('lang', language);
  await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(0.25);
  return player;
}

async function withinViewport(player: Page, target: Locator) {
  const bounds = await target.boundingBox();
  const viewport = player.viewportSize();
  expect(bounds).not.toBeNull(); expect(viewport).not.toBeNull();
  expect(bounds!.x).toBeGreaterThanOrEqual(0);
  expect(bounds!.y).toBeGreaterThanOrEqual(0);
  expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(viewport!.width + 1);
  expect(bounds!.y + bounds!.height).toBeLessThanOrEqual(viewport!.height + 1);
}

const interfaceExamples = [
    { language: 'zh-CN', name: '山海之间·穿越群山与湖泊的漫长旅程·导演剪辑完整版·中文字幕·高清原始画面与声音.mp4' },
    { language: 'ar', name: 'رحلة هادئة بين الجبال والبحيرات — النسخة السينمائية الكاملة مع ترجمة عربية وصوت أصلي.mp4' },
];

test('light-theme Drive keeps cinema volume controls transparent', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('theme', 'light');
    localStorage.setItem('theme-preference', 'light');
  });
  const text = catalog('en');
  const player = await openPlayer(page, 'en', 'Light theme cinema.mp4');
  try {
    await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
    await expect(page.locator('html')).toHaveClass(/light/);
    await expect(player.locator('html')).toHaveClass(/light/);
    const volume = player.getByRole('slider', { name: text.playback.volume_label, exact: true });
    await expect(volume).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)');
    await volume.press('Home');
    await expect(volume).toHaveValue('0');
    await expect(player.getByRole('button', { name: text.viewer.unmute, exact: true })).toBeVisible();
    await volume.press('End');
    await expect(volume).toHaveValue('1');
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).volume)).toBe(1);
    await player.screenshot({ path: test.info().outputPath('player-light-theme-volume.png') });
  } finally { if (!player.isClosed()) await player.close(); }
});

test('cinema layout uses floating glass island controls and no persistent next-part badge', async ({ page }) => {
  const text = catalog('en');
  const player = await openPlayer(page, 'en', 'Compact split cinema.mp4', true);
  try {
    await player.setViewportSize({ width: 1000, height: 720 });
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(1);
    await expect(player.locator('.media-next-ready')).toHaveCount(0);
    await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
    const header = await player.locator('.media-window-header').boundingBox();
    const controls = await player.locator('.media-window-controls').boundingBox();
    expect(header).not.toBeNull(); expect(controls).not.toBeNull();
    expect(header!.y).toBeGreaterThanOrEqual(10);
    expect(header!.height).toBeGreaterThanOrEqual(42); expect(header!.height).toBeLessThanOrEqual(48);
    expect(controls!.height).toBeGreaterThanOrEqual(68); expect(controls!.height).toBeLessThanOrEqual(96);
    expect(controls!.y + controls!.height).toBeLessThan(712);
    await expect(player.locator('.media-window-controls')).toHaveCSS('border-radius', '20px');
    await expect(player.locator('.media-seek-line')).toHaveCSS('height', '3px');
    await player.getByRole('button', { name: text.player.more, exact: true }).click();
    await withinViewport(player, player.getByRole('menu', { name: text.player.more, exact: true }));
    await player.screenshot({ path: test.info().outputPath('player-compact-cinema-menu.png') });
  } finally { if (!player.isClosed()) await player.close(); }
});

test('pointer seeking clears its focus frame while keyboard seeking stays visible', async ({ page }) => {
  const text = catalog('en');
  const player = await openPlayer(page, 'en', 'Seek focus cinema.mp4');
  try {
    await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
    const progress = player.getByRole('slider', { name: text.player.progress, exact: true });
    const track = player.locator('.media-seek-track');
    const bounds = await progress.boundingBox();
    expect(bounds).not.toBeNull();
    await progress.click({ position: { x: bounds!.width * 0.35, y: bounds!.height / 2 } });
    await expect(progress).toBeFocused();
    await expect.poll(() => player.locator('video:visible').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(6);
    await player.mouse.move(300, 220);
    await expect(player.locator('.media-window-controls')).toHaveAttribute('data-input-modality', 'pointer');
    // Chromium reports the default medium width (3px) even when outline-style
    // is none. Check the rendered style, not that unused numeric width.
    await expect(track).toHaveCSS('outline-style', 'none');
    await test.info().attach('pointer-seek-focus', { contentType: 'application/json', body: JSON.stringify(await track.evaluate(element => {
      const style = getComputedStyle(element);
      return { outline: style.outline, modality: element.closest('[data-input-modality]')?.getAttribute('data-input-modality'), inputFocused: element.matches(':focus-within') };
    })) });
    await player.screenshot({ path: test.info().outputPath('player-pointer-seek-no-focus-frame.png') });
    await player.keyboard.press('Tab');
    await player.keyboard.press('Shift+Tab');
    await expect(progress).toBeFocused();
    await expect(player.locator('.media-window-controls')).toHaveAttribute('data-input-modality', 'keyboard');
    await expect(track).toHaveCSS('outline-style', 'solid');
    await expect.poll(() => track.evaluate(element => parseFloat(getComputedStyle(element).outlineWidth))).toBeGreaterThan(0);
    const before = Number(await progress.inputValue());
    await progress.press('ArrowRight');
    await expect.poll(async () => Number(await progress.inputValue())).toBeGreaterThan(before);
    await expect(player.getByRole('region', { name: 'Seek focus cinema.mp4', exact: true })).toHaveAttribute('data-chrome-visible', 'true');
    await player.screenshot({ path: test.info().outputPath('player-keyboard-seek-focus.png') });
  } finally { if (!player.isClosed()) await player.close(); }
});

for (const example of interfaceExamples) {
  test(example.language + ' long titles and menus fit a 640 by 420 playback window', async ({ page }) => {
    const text = catalog(example.language);
    const player = await openPlayer(page, example.language, example.name, true);
    try {
      await player.setViewportSize({ width: 640, height: 420 });
      await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
      await expect(player.locator('html')).toHaveAttribute('dir', example.language === 'ar' ? 'rtl' : 'ltr');
      await expect(player.getByRole('heading', { name: example.name, exact: true })).toBeVisible();
      await withinViewport(player, player.locator('.media-window-header'));
      await withinViewport(player, player.locator('.media-window-title'));
      await withinViewport(player, player.locator('.media-window-controls'));
      await withinViewport(player, player.getByRole('button', { name: text.viewer.close_player, exact: true }));
      const dimensions = await player.locator('.media-window-title').evaluate(element => ({ width: element.clientWidth, full: element.scrollWidth, overflow: getComputedStyle(element).textOverflow }));
      expect(dimensions.full).toBeGreaterThan(dimensions.width); expect(dimensions.overflow).toBe('ellipsis');
      expect(await player.locator('video:visible').first().evaluate(element => getComputedStyle(element).objectFit)).toBe('contain');
      const chapters = player.getByRole('button', { name: text.player.chapters, exact: true });
      await chapters.click();
      const chapterMenu = player.getByRole('menu', { name: text.player.chapters, exact: true });
      await withinViewport(player, chapterMenu);
      await expect(chapterMenu.getByRole('menuitemradio')).toHaveCount(3);
      await expect(chapterMenu.getByRole('menuitemradio').nth(1)).toHaveAttribute('aria-label', text.player.chapter.replace('{{number}}', '2') + ' · 0:20');
      await player.screenshot({ path: test.info().outputPath('player-' + example.language + '-chapters-640.png') });
      await player.keyboard.press('Escape');
      await expect(chapterMenu).toHaveCount(0); await expect(chapters).toBeFocused();
      const more = player.getByRole('button', { name: text.player.more, exact: true });
      await more.click();
      const menu = player.getByRole('menu', { name: text.player.more, exact: true });
      await withinViewport(player, menu);
      await expect(menu.getByRole('menuitem', { name: text.viewer.use_local_player, exact: true })).toBeVisible();
      await player.screenshot({ path: test.info().outputPath('player-' + example.language + '-more-640.png') });
      await player.keyboard.press('Escape');
      await expect(menu).toHaveCount(0); await expect(more).toBeFocused();
      expect(player.isClosed()).toBe(false);
      await player.getByRole('button', { name: text.viewer.close_player, exact: true }).click();
      await expect.poll(() => player.isClosed()).toBe(true);
    } finally { if (!player.isClosed()) await player.close(); }
  });
}

test('playing controls hide after idle and stay present for focus, pause and an open menu', async ({ page }) => {
  const text = catalog('en');
  const player = await openPlayer(page, 'en', 'Cinema controls.mp4');
  try {
    const shell = player.getByRole('region', { name: 'Cinema controls.mp4', exact: true });
    const video = player.locator('video:visible').first();
    await player.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await player.mouse.move(400, 260);
    const before = await video.evaluate(element => (element as HTMLVideoElement).currentTime);
    await expect(shell).toHaveAttribute('data-chrome-visible', 'true');
    // Actual wall time and actual decoding, without synthetic media events or a clock override.
    await expect(shell).toHaveAttribute('data-chrome-visible', 'false', { timeout: 6000 });
    expect(await video.evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(before + 1.5);
    await player.mouse.move(410, 270);
    await expect(shell).toHaveAttribute('data-chrome-visible', 'true');
    const progress = player.getByRole('slider', { name: text.player.progress, exact: true });
    await progress.focus();
    await expect(progress).toBeFocused();
    const focusStart = await video.evaluate(element => (element as HTMLVideoElement).currentTime);
    await expect.poll(() => video.evaluate(element => (element as HTMLVideoElement).currentTime), { timeout: 6000 }).toBeGreaterThan(focusStart + 3);
    await expect(shell).toHaveAttribute('data-chrome-visible', 'true');
    await player.getByRole('button', { name: text.viewer.pause, exact: true }).click();
    await player.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    const pausedAt = await video.evaluate(element => (element as HTMLVideoElement).currentTime);
    await player.waitForTimeout(2800);
    await expect(shell).toHaveAttribute('data-chrome-visible', 'true');
    expect(await video.evaluate(element => (element as HTMLVideoElement).currentTime)).toBeCloseTo(pausedAt, 1);
    await player.getByRole('button', { name: text.viewer.play, exact: true }).click();
    const more = player.getByRole('button', { name: text.player.more, exact: true });
    await more.click();
    const menu = player.getByRole('menu', { name: text.player.more, exact: true });
    await expect(menu).toBeVisible();
    const menuStart = await video.evaluate(element => (element as HTMLVideoElement).currentTime);
    await expect.poll(() => video.evaluate(element => (element as HTMLVideoElement).currentTime), { timeout: 6000 }).toBeGreaterThan(menuStart + 3);
    await expect(shell).toHaveAttribute('data-chrome-visible', 'true'); await expect(menu).toBeVisible();
    await player.screenshot({ path: test.info().outputPath('player-focused-menu.png') });
    await player.keyboard.press('Escape');
    await expect(menu).toHaveCount(0); await expect(more).toBeFocused(); expect(player.isClosed()).toBe(false);
    await player.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await player.keyboard.press('Space');
    await expect(player.getByRole('button', { name: text.viewer.play, exact: true })).toBeVisible();
    expect(await video.evaluate(element => (element as HTMLVideoElement).paused)).toBe(true);
    await player.keyboard.press('Space');
    await expect.poll(() => video.evaluate(element => (element as HTMLVideoElement).paused)).toBe(false);
    await player.getByRole('button', { name: text.viewer.close_player, exact: true }).click();
    await expect.poll(() => player.isClosed()).toBe(true);
  } finally { if (!player.isClosed()) await player.close(); }
});
