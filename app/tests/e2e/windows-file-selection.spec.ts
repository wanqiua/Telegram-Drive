import { expect, test, type Page } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';

async function openRecents(page: Page, viewMode: 'list' | 'grid', failFirstMoveFrom?: number) {
  await desktopFixture(page, {
    platform: 'windows', settings: { viewMode, fileSortField: 'name', fileSortDirection: 'asc' }, failFirstMoveFrom,
    recentsFolders: [{ id: 9, name: 'Photos' }, { id: 10, name: 'Archive' }],
    recentsFiles: [
      { id: 42, folder_id: null, name: 'Saved report.txt' },
      { id: 42, folder_id: 9, name: 'Photos report.txt' },
      { id: 43, folder_id: 9, name: 'Another report.txt' },
    ],
  });
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Recents', exact: true })).toBeVisible({ timeout: 20_000 });
  const explorer = page.getByTestId('file-explorer');
  await expect(explorer.getByRole('group', { name: 'Saved report.txt' })).toBeVisible();
  return explorer;
}

test('Windows uses the compact navigation rail and keeps the account entry at the bottom', async ({ page }) => {
  await desktopFixture(page, { platform: 'windows', multipleProfiles: true });
  await page.goto('/');
  const rail = page.locator('.desktop-rail');
  const recents = rail.getByRole('button', { name: 'Recents', exact: true });
  await expect(rail).toBeVisible({ timeout: 20_000 });
  expect((await rail.boundingBox())?.width).toBe(44);
  expect((await recents.boundingBox())?.width).toBe(32);
  expect((await recents.boundingBox())?.height).toBe(32);
  expect((await recents.locator('svg').boundingBox())?.width).toBe(18);
  await expect(rail.locator('img[src="/logo.svg"]')).toHaveCount(0);
  const account = rail.getByRole('button', { name: /Accounts/ });
  await expect(account).toBeVisible();
  expect((await account.boundingBox())?.height).toBe(32);
  const bounds = (await rail.boundingBox())!;
  expect((await account.boundingBox())!.y).toBeGreaterThan(bounds.y + bounds.height / 2);
});

for (const mode of ['list', 'grid'] as const) {
  test('Windows Recents ' + mode + ' keeps duplicate message IDs separate during bulk selection', async ({ page }) => {
    const explorer = await openRecents(page, mode);
    const saved = explorer.getByRole('group', { name: 'Saved report.txt' });
    const photos = explorer.getByRole('group', { name: 'Photos report.txt' });
    const header = explorer.locator('[data-file-header]');
    const all = header.getByRole('checkbox', { name: 'Select all files' });
    const layout = () => Promise.all([header.boundingBox(), saved.boundingBox(), photos.boundingBox()]);
    await expect(all).toBeVisible();
    const initial = await layout();
    expect(initial[0]?.height).toBe(38);
    await expect(page.getByRole('button', { name: 'Upload', exact: true })).toBeVisible();
    await expect(explorer.getByRole('button', { name: /upload/i })).toHaveCount(0);

    await saved.getByText('Saved report.txt', { exact: true }).click();
    await expect(saved.getByRole('button', { pressed: true })).toBeVisible();
    await expect(photos.getByRole('button', { name: 'Select Photos report.txt' })).toBeVisible();
    await expect(all).toBeChecked({ indeterminate: true });
    await photos.getByRole('button', { name: 'Select Photos report.txt' }).click();
    await expect(header.getByText('2 files selected')).toBeVisible();
    expect(await layout()).toEqual(initial);

    await photos.press('Control+a');
    await expect(all).toBeChecked();
    await expect(header.getByText('3 files selected')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(all).not.toBeChecked();
    expect(await layout()).toEqual(initial);

    await saved.getByRole('button', { name: 'Select Saved report.txt' }).click();
    await photos.getByRole('button', { name: 'Select Photos report.txt' }).click();
    await header.getByRole('button', { name: 'Delete', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'Delete Files' });
    await expect(dialog.getByRole('listitem')).toHaveText(['Saved report.txt', 'Photos report.txt']);
    await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);
    await expect(header.getByText('2 files selected')).toBeVisible();
    await header.getByRole('button', { name: 'Delete', exact: true }).click();
    await dialog.getByRole('button', { name: 'Delete All', exact: true }).click();
    await expect.poll(async () => (await nativeCalls(page, 'cmd_delete_file')).map(call => call.args)).toEqual([
      { ownerId: '101', messageId: 42, folderId: null },
      { ownerId: '101', messageId: 42, folderId: 9 },
    ]);
    await expect(all).not.toBeChecked();
    await expect(explorer.getByRole('group', { name: 'Another report.txt' })).toBeVisible();
  });
}

test('Windows Recents moves files by source and skips files already at the destination', async ({ page }) => {
  const explorer = await openRecents(page, 'list');
  await explorer.getByRole('checkbox', { name: 'Select all files' }).click();
  await explorer.getByRole('button', { name: 'Move to...', exact: true }).click();
  const move = page.getByRole('dialog', { name: 'Move to Folder' });
  await move.getByRole('button', { name: 'Photos', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_move_files')).map(call => call.args)).toEqual([
    { ownerId: '101', messageIds: [42], sourceFolderId: null, targetFolderId: 9 },
  ]);
  await expect(explorer.getByRole('button', { name: 'Clear · Photos report.txt' })).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Clear · Another report.txt' })).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Clear · Saved report.txt' })).toHaveCount(0);
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Photos', exact: true })).toBeVisible();
  await expect(explorer.getByRole('group', { name: 'Saved report.txt' })).toBeVisible();
  await expect(explorer.getByRole('checkbox', { name: 'Select all files' })).not.toBeChecked();
});

test('Windows Recents keeps a failed source selected for retry', async ({ page }) => {
  const explorer = await openRecents(page, 'list', 9);
  await explorer.getByRole('checkbox', { name: 'Select all files' }).click();
  const moveToArchive = async () => {
    await explorer.getByRole('button', { name: 'Move to...', exact: true }).click();
    await page.getByRole('dialog', { name: 'Move to Folder' }).getByRole('button', { name: 'Archive', exact: true }).click();
  };
  const moves = async () => (await nativeCalls(page, 'cmd_move_files')).map(call => call.args);
  const saved = { ownerId: '101', messageIds: [42], sourceFolderId: null, targetFolderId: 10 };
  const photos = { ownerId: '101', messageIds: [42, 43], sourceFolderId: 9, targetFolderId: 10 };
  await moveToArchive();
  await expect.poll(moves).toEqual([saved, photos]);
  await expect(explorer.getByText('2 files selected')).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Clear · Saved report.txt' })).toHaveCount(0);
  await moveToArchive();
  await expect.poll(moves).toEqual([saved, photos, photos]);
  await expect(explorer.getByRole('checkbox', { name: 'Select all files' })).not.toBeChecked();
  await page.getByRole('group', { name: 'Archive', exact: true }).getByText('Archive', { exact: true }).click();
  for (const name of ['Saved report.txt', 'Photos report.txt', 'Another report.txt']) {
    await expect(explorer.getByRole('group', { name })).toBeVisible();
  }
});


test('Windows keeps a pending move reserved for its account across account switches', async ({ page }) => {
  await desktopFixture(page, {
    multipleProfiles: true, holdFirstMove: true,
    recentsFolders: [{ id: 9, name: 'Photos' }],
    recentsFiles: [
      { id: 42, folder_id: null, name: 'Alice report.txt', ownerId: '101' },
      { id: 42, folder_id: null, name: 'Bob report.txt', ownerId: '202' },
    ],
  });
  await page.goto('/');
  const switchTo = (owner: number) => page.evaluate(id => (window as any).__desktopTest.accountControl.select(id), owner);
  const explorer = page.getByTestId('file-explorer');
  const move = page.getByRole('dialog', { name: /to Folder$/i });
  const moveToPhotos = async (name: string) => {
    await explorer.getByText(name, { exact: true }).click();
    await explorer.getByRole('button', { name: 'Move to...', exact: true }).click();
    await move.getByRole('button', { name: 'Photos', exact: true }).click();
    await expect(move).toHaveCount(0);
  };
  const owners = async () => (await nativeCalls(page, 'cmd_move_files')).map(call => call.args.ownerId);
  await moveToPhotos('Alice report.txt');
  await expect.poll(owners).toEqual(['101']);
  await switchTo(202);
  await moveToPhotos('Bob report.txt');
  await expect.poll(owners).toEqual(['101', '202']);
  await switchTo(101);
  await moveToPhotos('Alice report.txt');
  expect(await owners()).toEqual(['101', '202']);
  await page.evaluate(() => (window as any).__desktopTest.releaseMove());
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(explorer.getByRole('group', { name: 'Alice report.txt' })).toBeVisible();
  await expect(explorer.getByRole('group', { name: 'Bob report.txt' })).toHaveCount(0);
});

test('Windows dismisses a file deletion confirmation when the vault locks', async ({ page }) => {
  await desktopFixture(page, { protectedAlias: true, encryptionReady: true, vaultState: 'unlocked' });
  await page.goto('/');
  const explorer = page.getByTestId('file-explorer');
  await explorer.getByText('original-secret.txt', { exact: true }).click();
  await explorer.getByRole('button', { name: 'Delete', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Delete Files' });
  await expect(dialog.getByRole('listitem')).toHaveText('original-secret.txt');
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.vaultLocked = true;
    state.emit('vault-locked', 'manual');
  });
  await expect(dialog).toHaveCount(0);
  await expect(explorer.getByText('Protected file.tdenc', { exact: true })).toBeVisible();
  await expect(page.locator('body')).not.toContainText('original-secret.txt');
  expect(await nativeCalls(page, 'cmd_delete_file')).toHaveLength(0);
});
