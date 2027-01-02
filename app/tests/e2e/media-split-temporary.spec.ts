import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { desktopFixture, nativeCalls, openSettings } from './desktop-fixture';

// Production application/providers/settings and native IPC boundary. Replies
// are controlled; native E2Es must establish real temporary-file removal and
// ownership/recovery protections. No developer fixture page is used.
const GiB = 1024 ** 3;
const originalStatus = {
  directory: 'C:/fixture/telegram-drive-staging', total_bytes: 8 * GiB,
  reclaimable_bytes: 6 * GiB, retained_bytes: 2 * GiB, entry_count: 4,
  reclaimable_entries: 2, retained_entries: 2, errors: [],
};
const clearResult = { freed_bytes: 6 * GiB, removed_entries: 2, skipped_entries: 2, failed_entries: 0, remaining_bytes: 2 * GiB, errors: [] };
const card = (page: Page) => page.getByRole('region', { name: 'Upload split temporary files', exact: true });
async function openStorage(page: Page) {
  await page.goto('/'); await openSettings(page);
  await expect(card(page)).toBeVisible();
}
async function confirmCleanup(page: Page) {
  await card(page).getByRole('button', { name: 'Clean unused split files', exact: true }).click();
  const confirmation = page.getByRole('dialog', { name: 'Clean upload split temporary files?', exact: true });
  await expect(confirmation).toBeVisible();
  await confirmation.getByRole('button', { name: 'Clean unused split files', exact: true }).click();
}

test('upload split cleanup reviews its own size, cancels safely and refreshes actual results', async ({ page }) => {
  await desktopFixture(page, { splitTemporary: { status: originalStatus, clearResult } });
  await openStorage(page);
  await expect(card(page)).toContainText('8 GB'); await expect(card(page)).toContainText('6 GB'); await expect(card(page)).toContainText('2 GB');
  await expect(card(page)).toContainText(originalStatus.directory);
  await card(page).getByRole('button', { name: 'Clean unused split files', exact: true }).click();
  const confirmation = page.getByRole('dialog', { name: 'Clean upload split temporary files?', exact: true });
  await expect(confirmation).toContainText('Original files and uploads on Telegram are preserved.');
  await expect(confirmation).toContainText('Split files for running or paused tasks, upload recovery data and unconfirmed publications are retained.');
  await confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
  expect(await nativeCalls(page, 'cmd_media_split_temp_clear')).toHaveLength(0);
  await confirmCleanup(page);
  const result = card(page).getByRole('status', { name: 'Split temporary cleanup result', exact: true });
  await expect(result).toContainText('Freed: 6 GB'); await expect(result).toContainText('Removed folders: 2');
  await expect(result).toContainText('Skipped folders: 2'); await expect(result).toContainText('Failed folders: 0'); await expect(result).toContainText('Remaining: 2 GB');
  await expect(card(page).getByRole('button', { name: 'Clean unused split files', exact: true })).toBeDisabled();
  expect(await nativeCalls(page, 'cmd_media_split_temp_clear')).toEqual([{ command: 'cmd_media_split_temp_clear', args: { ownerId: '101' } }]);
  expect(await nativeCalls(page, 'cmd_clean_cache')).toHaveLength(0);
  expect(await nativeCalls(page, 'cmd_clear_transcode_cache')).toHaveLength(0);
  expect(await nativeCalls(page, 'cmd_media_split_temp_status')).toHaveLength(2);
  await page.screenshot({ path: test.info().outputPath('split-temporary-cleanup-result.png') });
});

test('ordinary local cache explains its scope and does not invoke upload split cleanup', async ({ page }) => {
  await desktopFixture(page, { splitTemporary: { status: originalStatus, clearResult } });
  await openStorage(page);
  const local = page.getByText('Clear Local Cache', { exact: true }).locator('..').locator('..').locator('..');
  await expect(local).toContainText('playback HLS, previews and thumbnails');
  await expect(local).toContainText('Upload split temporary files and the separate transcode cache are excluded.');
  await local.getByRole('button', { name: 'Clear', exact: true }).click();
  await page.getByRole('dialog', { name: 'Clear Cache', exact: true }).getByRole('button', { name: 'Clear', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_clean_cache')).length).toBe(1);
  expect(await nativeCalls(page, 'cmd_media_split_temp_clear')).toHaveLength(0);
  await expect(card(page)).toContainText('8 GB');
});

test('partial cleanup reports failures and retained space without claiming complete success', async ({ page }) => {
  const mixed = { freed_bytes: 3 * GiB, removed_entries: 1, skipped_entries: 2, failed_entries: 1, remaining_bytes: 5 * GiB, errors: [{ entry: 'owned-failed', code: 'DELETE_FAILED' }] };
  await desktopFixture(page, { splitTemporary: { status: originalStatus, clearResult: mixed } });
  await openStorage(page); await confirmCleanup(page);
  const result = card(page).getByRole('alert', { name: 'Split temporary cleanup result', exact: true });
  await expect(result).toContainText('Cleanup incomplete'); await expect(result).toContainText('Freed: 3 GB');
  await expect(result).toContainText('Failed folders: 1'); await expect(result).toContainText('Remaining: 5 GB');
  await expect(card(page)).toContainText('Retained: 2 GB');
  await expect(page.getByText('Temporary files cleaned successfully', { exact: true })).toHaveCount(0);
  await expect(card(page).getByRole('button', { name: 'Clean unused split files', exact: true })).toBeEnabled();
});

test('native protection reasons count as safe skips rather than deletion failures', async ({ page }) => {
  const protectedEntries = ['TASK_IN_USE', 'RESUME_DATA', 'UNKNOWN_OWNER', 'SOURCE_MISSING', 'IN_USE'].map((code, index) => ({ entry: 'protected-' + index, code }));
  const measured = { ...originalStatus, total_bytes: 14 * GiB, reclaimable_bytes: 3 * GiB, retained_bytes: 11 * GiB, entry_count: 6, reclaimable_entries: 1, retained_entries: 5, errors: protectedEntries };
  const cleared = { freed_bytes: 3 * GiB, removed_entries: 1, skipped_entries: 5, failed_entries: 0, remaining_bytes: 11 * GiB, errors: protectedEntries };
  await desktopFixture(page, { splitTemporary: { status: measured, clearResult: cleared } });
  await openStorage(page);
  await expect(card(page)).toContainText('Folders with missing originals or unknown ownership are retained too.');
  await confirmCleanup(page);
  const result = card(page).getByRole('status', { name: 'Split temporary cleanup result', exact: true });
  await expect(result).toContainText('Cleanup complete'); await expect(result).toContainText('Freed: 3 GB');
  await expect(result).toContainText('Removed folders: 1'); await expect(result).toContainText('Skipped folders: 5');
  await expect(result).toContainText('Failed folders: 0'); await expect(result).toContainText('Remaining: 11 GB');
  await expect(card(page)).toContainText('Retained: 11 GB');
  await expect(card(page).getByRole('alert')).toHaveCount(0);
  await expect(card(page).getByText('Some folders could not be removed and remain on disk.', { exact: true })).toHaveCount(0);
  expect(await nativeCalls(page, 'cmd_media_split_temp_clear')).toEqual([{ command: 'cmd_media_split_temp_clear', args: { ownerId: '101' } }]);
});

test('cleanup failure remains visible and a later successful retry refreshes the measured space', async ({ page }) => {
  await desktopFixture(page, { splitTemporary: { status: originalStatus, clearResult, clearError: true } });
  await openStorage(page); await confirmCleanup(page);
  await expect(card(page).getByRole('alert')).toContainText('Temporary files could not be cleaned.');
  await expect(card(page)).toContainText('8 GB');
  await expect(page.getByText('Temporary files cleaned successfully', { exact: true })).toHaveCount(0);
  await page.evaluate(() => { (window as any).__desktopTest.splitTemporary.clearError = false; });
  await confirmCleanup(page);
  await expect(card(page).getByRole('status', { name: 'Split temporary cleanup result', exact: true })).toContainText('Freed: 6 GB');
  expect(await nativeCalls(page, 'cmd_media_split_temp_clear')).toHaveLength(2);
});

test('a delayed cleanup result cannot publish after Settings closes or the account changes', async ({ page }) => {
  await desktopFixture(page, { splitTemporary: { status: originalStatus, clearResult, holdClear: true } });
  await openStorage(page); await confirmCleanup(page);
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_split_temp_clear')).length).toBe(1);
  await page.getByRole('dialog', { name: 'Settings', exact: true }).getByRole('button', { name: 'Done', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Settings', exact: true })).toHaveCount(0);
  await page.evaluate(() => { (window as any).__desktopTest.splitTemporary.releaseClear(); });
  await openSettings(page);
  await expect(card(page)).toBeVisible();
  await expect(card(page).getByRole('status', { name: 'Split temporary cleanup result', exact: true })).toHaveCount(0);
  await page.evaluate(value => { const state = (window as any).__desktopTest; state.splitTemporary.status = value; state.splitTemporary.holdClear = true; }, originalStatus);
  await card(page).getByRole('button', { name: 'Refresh split temporary files', exact: true }).click();
  await confirmCleanup(page);
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_split_temp_clear')).length).toBe(2);
  await page.evaluate(() => { const state = (window as any).__desktopTest; state.owner = '202'; state.splitTemporary.releaseClear(); });
  await expect(card(page).getByRole('alert')).toContainText('Your account changed. Refresh the temporary-file status.');
  await expect(card(page).getByRole('status', { name: 'Split temporary cleanup result', exact: true })).toHaveCount(0);
  await expect(card(page).getByRole('button', { name: 'Clean unused split files', exact: true })).toBeDisabled();
});

test('Chinese upload split cleanup localizes its scope, confirmation and measured result', async ({ page }) => {
  const catalog = JSON.parse(readFileSync(new URL('../../src/i18n/locales/zh-CN.json', import.meta.url), 'utf8'));
  const copy = catalog.split_temporary;
  await desktopFixture(page, { settings: { language: 'zh-CN' }, splitTemporary: { status: originalStatus, clearResult } });
  await page.goto('/');
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  await page.getByRole('button', { name: catalog.common.preferences, exact: true }).click();
  await page.getByRole('menu').getByRole('button', { name: catalog.common.preferences, exact: true }).click();
  const localized = page.getByRole('region', { name: copy.title, exact: true });
  await expect(localized).toBeVisible();
  await expect(localized).toContainText(copy.description); await expect(localized).toContainText(copy.protected);
  await expect(localized).toContainText(copy.total.replace('{{size}}', '8 GB'));
  await expect(localized).toContainText(copy.reclaimable.replace('{{size}}', '6 GB'));
  await expect(localized).toContainText(copy.retained.replace('{{size}}', '2 GB'));
  await expect(page.getByText(copy.local_scope, { exact: true })).toBeVisible();
  await localized.getByRole('button', { name: copy.clean, exact: true }).click();
  const confirmation = page.getByRole('dialog', { name: copy.confirm_title, exact: true });
  await expect(confirmation).toContainText(copy.confirm);
  await expect(confirmation).toContainText('原文件和已上传到 Telegram 的内容会保留。');
  await confirmation.getByRole('button', { name: copy.clean, exact: true }).click();
  const result = localized.getByRole('status', { name: copy.result_label, exact: true });
  await expect(result).toContainText(copy.complete);
  await expect(result).toContainText(copy.freed.replace('{{size}}', '6 GB'));
  await expect(result).toContainText(copy.removed.replace('{{number}}', '2'));
  await expect(result).toContainText(copy.skipped.replace('{{number}}', '2'));
  await expect(result).toContainText(copy.failed.replace('{{number}}', '0'));
  await expect(result).toContainText(copy.remaining.replace('{{size}}', '2 GB'));
  await expect(localized.getByRole('button', { name: copy.clean, exact: true })).toBeDisabled();
  expect(await nativeCalls(page, 'cmd_media_split_temp_clear')).toEqual([{ command: 'cmd_media_split_temp_clear', args: { ownerId: '101' } }]);
  expect(await nativeCalls(page, 'cmd_clean_cache')).toHaveLength(0);
  await localized.screenshot({ path: test.info().outputPath('split-temporary-zh-CN.png') });
});
