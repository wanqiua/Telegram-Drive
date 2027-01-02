import { expect, test } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve, join } from 'node:path';

const files = [
  { id: 42, key: '9:42', folder_id: 9, name: 'Film.mp4', size: 1000, mime_type: 'video/mp4', file_ext: 'mp4', tags: ['movie'], encryption_state: 'plain' },
  { id: 43, key: '9:43', folder_id: 9, name: 'Private.bin', size: 1000, tags: [], encryption_state: 'encrypted_locked' },
];

test('different old segment names can be selected, ordered and combined locally without uploading', async ({ page }) => {
  await desktopFixture(page, { desktopFiles: [
    { ...files[0], id:70, key:'9:70', name:'Little_0_cos_Mai_Xiaowen.mp4' },
    { ...files[0], id:71, key:'9:71', name:'Little 0 cos Mai Xiaowen The plot is 50 minutes.mp4' },
  ] });
  await page.goto('/');
  await page.getByRole('group', { name:'Photos', exact:true }).getByText('Photos', { exact:true }).click();
  await expect(page.getByRole('heading', { name:'Photos', exact:true })).toBeVisible();
  await page.getByRole('group', { name:'Little_0_cos_Mai_Xiaowen.mp4', exact:true }).click({ modifiers:['Control'] });
  await page.getByRole('group', { name:'Little 0 cos Mai Xiaowen The plot is 50 minutes.mp4', exact:true }).click({ modifiers:['Control'] });
  await page.getByRole('group', { name:'Little_0_cos_Mai_Xiaowen.mp4', exact:true }).click({ button:'right' });
  await page.getByRole('button', { name:'Combine split video in Drive', exact:true }).click();
  const dialog = page.getByRole('dialog', { name:'Combine split video in Drive', exact:true });
  await dialog.getByRole('button', { name:'Move Little_0_cos_Mai_Xiaowen.mp4 up', exact:true }).click();
  await expect.poll(async () => (await nativeCalls(page,'cmd_inspect_split_media')).at(-1)?.args.messageIds).toEqual([70,71]);
  await dialog.getByRole('button', { name:'Combine split video in Drive', exact:true }).click();
  await expect(dialog).toHaveCount(0);
  expect((await nativeCalls(page,'cmd_group_split_media')).at(-1)?.args.messageIds).toEqual([70,71]);
  expect(await nativeCalls(page,'cmd_transfer_enqueue_many')).toHaveLength(0);
});

test('desktop right-click edits tags and the home filter updates without opening the library', async ({ page }) => {
  await desktopFixture(page, { desktopFiles: files });
  await page.goto('/');
  const film = page.getByRole('group', { name: 'Film.mp4', exact: true });
  await expect(film).toBeVisible();
  await film.click({ button: 'right' });
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await page.getByRole('button', { name: 'Edit tags', exact: true }).click({ timeout: 3000 });
  const editor = page.getByRole('dialog', { name: 'Edit tags', exact: true });
  await editor.getByLabel('Enter tags, separated by spaces', { exact: true }).fill('#收藏');
  await editor.getByRole('button', { name: 'Add tag', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_edit_file_tags')).length).toBe(1);
  await expect(film.getByRole('button', { name: '#收藏', exact: true })).toBeVisible();
  await editor.getByRole('button', { name: 'Close', exact: true }).click();
  await film.getByRole('button', { name: '#收藏', exact: true }).click();
  await expect(page.getByTestId('workspace-hub')).toHaveCount(0);
  await expect(page.getByRole('group', { name: 'Private.bin', exact: true })).toHaveCount(0);
  await page.getByTestId('desktop-tag-filter').getByRole('button', { name: 'Untagged', exact: true }).click();
  await expect(page.getByRole('group', { name: 'Private.bin', exact: true })).toBeVisible();
  await expect(film).toHaveCount(0);
});

test('home tag filter searches across folders and keeps the account scope', async ({ page }) => {
  await desktopFixture(page, { desktopFiles: files });
  await page.goto('/');
  await page.getByTestId('toggle-tag-filter').click();
  const filter = page.getByTestId('desktop-tag-filter');
  await filter.getByRole('button', { name: '#movie', exact: true }).click();
  await filter.getByLabel('Tag filter scope', { exact: true }).selectOption('all');
  await expect.poll(async () => (await nativeCalls(page, 'cmd_get_tagged_files')).length).toBeGreaterThan(0);
  expect((await nativeCalls(page, 'cmd_get_tagged_files')).at(-1)?.args).toMatchObject({ ownerId: '101', tags: ['movie'], matchAny: true, untagged: false });
  await expect(page.getByRole('group', { name: 'Film.mp4', exact: true })).toBeVisible();
  await expect(page.getByRole('group', { name: 'Private.bin', exact: true })).toHaveCount(0);
});

test('failed common-tag removal keeps the tag and never reports success', async ({ page }) => {
  await desktopFixture(page, { workspaceFiles: files });
  await page.addInitScript(() => sessionStorage.setItem('fixture-common-tags-101', JSON.stringify([{ name: 'movie', color: '#3b82f6' }])));
  await page.goto('/');
  await page.getByRole('button', { name: 'Tags', exact: true }).click();
  await page.evaluate(() => { (window as any).__desktopTest.commonTagSaveFails = true; });
  const tags = page.getByRole('dialog', { name: 'Edit tags', exact: true });
  await tags.getByRole('button', { name: 'Remove movie shortcut', exact: true }).click({ timeout: 3000 });
  await expect(tags.getByRole('alert')).toBeVisible();
  await expect(tags.getByRole('button', { name: '#movie', exact: true })).toBeVisible();
  await expect(page.locator('[data-sonner-toast]').filter({ hasText: 'Remove movie shortcut' })).toHaveCount(0);
});

test('an ungrouped legacy part exposes inspection and zero-reupload merge without creating an upload job', async ({ page }) => {
  const parts = Array.from({ length: 7 }, (_, index) => ({ id: 70 + index, key: '9:' + (70 + index), folder_id: 9, name: 'Legacy movie - ' + String(index + 1).padStart(3, '0') + ' of 007.mp4', size: 1000, file_ext: 'mp4', encryption_state: 'plain' }));
  await desktopFixture(page, { desktopFiles: parts });
  await page.goto('/');
  const row = page.getByRole('group', { name: parts[0].name, exact: true });
  await expect(row).toBeVisible();
  await row.click({ button: 'right' });
  await expect(page.getByRole('button', { name: 'Combine split video in Drive', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Merge Telegram album without reuploading', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.locator('ol li')).toHaveCount(7);
  await expect(dialog.getByRole('checkbox', { name: 'Keep original Telegram messages', exact: true })).toBeChecked();
  await dialog.getByRole('button', { name: 'Merge Telegram album without reuploading', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_merge_legacy_split_video')).length).toBe(1);
  expect((await nativeCalls(page, 'cmd_merge_legacy_split_video'))[0].args).toMatchObject({ ownerId: '101', folderId: 9, messageId: 70, removeOriginals: false });
  expect(await nativeCalls(page, 'cmd_transfer_enqueue_many')).toHaveLength(0);
});

test('split video plays actual media, seeks across parts and saves a global playback position', async ({ page }) => {
  const scratch = mkdtempSync(join(tmpdir(), 'telegram-drive-player-e2e-'));
  try {
    const video = join(scratch, 'clip.mp4');
    const ffmpeg = process.env.TELEGRAM_DRIVE_TEST_FFMPEG ?? 'ffmpeg';
    execFileSync(ffmpeg, ['-hide_banner', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=160x120:rate=24', '-t', '3', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', video], { windowsHide: true });
    const bytes = readFileSync(video);
    const parts = Array.from({ length: 3 }, (_, index) => ({ message_id: 70 + index, part_index: index + 1, size: bytes.length, name: 'clip-' + index + '.mp4' }));
    await desktopFixture(page, { settings: { viewMode: 'grid' }, desktopFiles: [{ id: 70, key: '9:70', folder_id: 9, name: 'Split movie.mp4', size: bytes.length * 3, file_ext: 'mp4', encryption_state: 'plain', split_media: { kind: 'video', parts, caption_message_id: 70, is_legacy_ungrouped: true } }] });
    await page.context().route('http://localhost:14201/stream/**', route => route.fulfill({ status: 200, contentType: 'video/mp4', headers: { 'Accept-Ranges': 'bytes', 'Access-Control-Allow-Origin': '*' }, body: bytes }));
    await page.goto('/');
    const opened = page.waitForEvent('popup');
    // The row also contains tag buttons. Double-click the actual file label,
    // so a button at the row's center cannot consume the playback gesture.
    await page.getByRole('group', { name: 'Split movie.mp4', exact: true }).dblclick();
    const popup = await opened;
    const player = popup.getByRole('region', { name: 'Split movie.mp4', exact: true });
    await expect(player.locator('video').first()).toBeVisible();
    await expect.poll(() => player.locator('video').first().evaluate(element => (element as HTMLVideoElement).currentTime)).toBeGreaterThan(0);
    await player.getByRole('button', { name: 'Pause', exact: true }).click();
    const seek = player.getByRole('slider', { name: 'Playback progress', exact: true });
    await expect(seek).toBeEnabled();
    const bounds = await seek.boundingBox();
    if (!bounds) throw new Error('Missing video seek control');
    await seek.click({ position: { x: bounds.width * 0.8, y: bounds.height / 2 } });
    await expect(player).toContainText('Part 3 / 3');
    await popup.getByRole('button', { name: 'Close media player', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'progress').length).toBeGreaterThan(0);
    const progress = (await nativeCalls(page, 'cmd_playback_mutate')).filter(call => call.args.mutation.type === 'progress').at(-1);
    expect(progress.args.mutation.positionMs).toBeGreaterThan(6000);
    const reopened = page.waitForEvent('popup');
    await page.getByRole('group', { name: 'Split movie.mp4', exact: true }).dblclick();
    const resumed = await reopened;
    await expect(resumed.getByRole('region', { name: 'Split movie.mp4', exact: true })).toContainText('Part 3 / 3');
    await resumed.getByRole('button', { name: 'Close media player', exact: true }).click();
  } finally { rmSync(scratch, { recursive: true, force: true }); }
});
