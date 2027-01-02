import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { desktopFixture, nativeCalls, openSettings } from './desktop-fixture';

// Production settings and private native storage boundary; native filesystem,
// volume admission and recovery lifecycles are verified by native E2Es.
const storage = (page: Page) => page.getByRole('region', { name: 'Upload split storage', exact: true });
async function showStorage(page: Page) { await page.goto('/'); await openSettings(page); await expect(storage(page)).toBeVisible(); }

test('split storage saves a chosen folder and capacity only on this device', async ({ page }) => {
  await desktopFixture(page, { splitStorage: { pickedDirectory: 'D:/fixture/split' } });
  await showStorage(page);
  await expect(storage(page)).toContainText('Saved only on this device; excluded from settings sync.');
  await expect(storage(page)).toContainText('Existing and paused uploads keep their temporary files in the original locations.');
  await storage(page).getByRole('button', { name: 'Choose temporary folder', exact: true }).click();
  await expect(storage(page)).toContainText('D:/fixture/split');
  await storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true }).fill('16');
  await storage(page).getByRole('spinbutton', { name: 'Keep free space (GB)', exact: true }).fill('3');
  await storage(page).getByRole('button', { name: 'Save split storage settings', exact: true }).click();
  await expect(storage(page).getByRole('status')).toContainText('Split storage settings saved.');
  await expect(storage(page)).toContainText('D:/fixture/split/telegram-drive-staging');
  expect(await nativeCalls(page, 'cmd_media_split_storage_set')).toEqual([{ command: 'cmd_media_split_storage_set', args: { ownerId: '101', directory: 'D:/fixture/split', maxCacheGb: 16, reserveGb: 3 } }]);
  const settings = await page.evaluate(() => (window as any).__desktopTest.stores['settings.json'].settings);
  expect(JSON.stringify(settings)).not.toContain('D:/fixture/split');
  expect(settings).not.toHaveProperty('maxCacheGb'); expect(settings).not.toHaveProperty('reserveGb');
  await page.reload(); await openSettings(page);
  await expect(storage(page)).toContainText('D:/fixture/split/telegram-drive-staging');
  await expect(storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true })).toHaveValue('16');
  await expect(storage(page).getByRole('spinbutton', { name: 'Keep free space (GB)', exact: true })).toHaveValue('3');
  await storage(page).getByRole('button', { name: 'Use system temporary folder', exact: true }).click();
  await storage(page).getByRole('button', { name: 'Save split storage settings', exact: true }).click();
  await expect(storage(page)).toContainText('System temporary folder');
  expect((await nativeCalls(page, 'cmd_media_split_storage_set')).at(-1)?.args.directory).toBeNull();
  await storage(page).screenshot({ path: test.info().outputPath('split-storage-settings.png') });
});

test('invalid split capacity and a refused folder never report saved settings', async ({ page }) => {
  await desktopFixture(page, { splitStorage: { pickedDirectory: 'D:/fixture/refused', setError: true } });
  await showStorage(page);
  await storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true }).fill('3');
  await expect(storage(page).getByRole('button', { name: 'Save split storage settings', exact: true })).toBeDisabled();
  expect(await nativeCalls(page, 'cmd_media_split_storage_set')).toHaveLength(0);
  await storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true }).fill('8');
  await storage(page).getByRole('button', { name: 'Choose temporary folder', exact: true }).click();
  await storage(page).getByRole('button', { name: 'Save split storage settings', exact: true }).click();
  await expect(storage(page).getByRole('alert')).toContainText('Could not save split storage settings.');
  await expect(storage(page).getByText('Split storage settings saved.', { exact: true })).toHaveCount(0);
  await page.evaluate(() => { (window as any).__desktopTest.splitStorage.setError = false; });
  await storage(page).getByRole('button', { name: 'Save split storage settings', exact: true }).click();
  await expect(storage(page).getByRole('status')).toContainText('Split storage settings saved.');
  await expect(storage(page)).toContainText('D:/fixture/refused/telegram-drive-staging');
});

test('a pending storage save cannot display a result in a new Settings session or account', async ({ page }) => {
  await desktopFixture(page, { splitStorage: { holdSet: true } });
  await showStorage(page);
  await storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true }).fill('12');
  await storage(page).getByRole('button', { name: 'Save split storage settings', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_split_storage_set')).length).toBe(1);
  await page.getByRole('dialog', { name: 'Settings', exact: true }).getByRole('button', { name: 'Done', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Settings', exact: true })).toHaveCount(0);
  await page.evaluate(() => { (window as any).__desktopTest.splitStorage.releaseSet(); });
  await openSettings(page); await expect(storage(page)).toBeVisible();
  await expect(storage(page).getByText('Split storage settings saved.', { exact: true })).toHaveCount(0);
  await expect(storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true })).toHaveValue('12');
  await page.evaluate(() => { (window as any).__desktopTest.splitStorage.holdSet = true; });
  await storage(page).getByRole('spinbutton', { name: 'Split cache limit (GB)', exact: true }).fill('16');
  await storage(page).getByRole('button', { name: 'Save split storage settings', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_media_split_storage_set')).length).toBe(2);
  await page.evaluate(() => { const state = (window as any).__desktopTest; state.owner = '202'; state.splitStorage.releaseSet(); });
  await expect(storage(page).getByRole('alert')).toContainText('Your account changed. Reload the split storage settings.');
  await expect(storage(page).getByText('Split storage settings saved.', { exact: true })).toHaveCount(0);
});

test('Chinese split storage keeps its controls, help and saved result in Chinese', async ({ page }) => {
  const catalog = JSON.parse(readFileSync(new URL('../../src/i18n/locales/zh-CN.json', import.meta.url), 'utf8'));
  const copy = catalog.split_storage;
  await desktopFixture(page, { settings: { language: 'zh-CN' }, splitStorage: { pickedDirectory: 'D:/fixture/split' } });
  await page.goto('/');
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  await page.getByRole('button', { name: catalog.common.preferences, exact: true }).click();
  await page.getByRole('menu').getByRole('button', { name: catalog.common.preferences, exact: true }).click();
  const localized = page.getByRole('region', { name: copy.title, exact: true });
  await expect(localized).toBeVisible();
  for (const key of ['description', 'device_only', 'folder_note', 'limits']) {
    await expect(localized).toContainText(copy[key]);
  }
  await localized.getByRole('button', { name: copy.choose, exact: true }).click();
  await localized.getByRole('spinbutton', { name: copy.maximum, exact: true }).fill('16');
  await localized.getByRole('button', { name: copy.save, exact: true }).click();
  await expect(localized.getByRole('status')).toContainText(copy.saved);
  expect(await localized.innerText()).not.toMatch(/[\u3040-\u30ff\uac00-\ud7af]/);
  expect(await nativeCalls(page, 'cmd_media_split_storage_set')).toEqual([{ command: 'cmd_media_split_storage_set', args: { ownerId: '101', directory: 'D:/fixture/split', maxCacheGb: 16, reserveGb: 2 } }]);
  await localized.screenshot({ path: test.info().outputPath('split-storage-zh-CN.png') });
});
