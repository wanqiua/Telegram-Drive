import { expect, test, type Page } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';

async function openRecents(page: Page, viewMode: 'list' | 'grid', options: Pick<
  NonNullable<Parameters<typeof desktopFixture>[1]>, 'desktopFolders' | 'failFirstMoveFrom'
> = {}) {
  await desktopFixture(page, {
    platform: 'windows',
    settings: { viewMode, fileSortField: 'name', fileSortDirection: 'asc', zipFolders: true },
    desktopFiles: [
      { folder_id: null, name: 'Saved report.txt' },
      { folder_id: 9, name: 'Photos report.txt' },
      { folder_id: 9, name: 'Another report.txt', id: 43 },
    ].map(file => ({ id: 42, type: 'file', size: 100, tags: [], encryption_state: 'plain', ...file })),
    ...options,
  });
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Recents', exact: true })).toBeVisible();
  const explorer = page.getByTestId('file-explorer');
  await expect(explorer.getByRole('group', { name: 'Saved report.txt' })).toBeVisible();
  return explorer;
}

test('Windows uses the compact navigation rail and keeps the account entry at the bottom', async ({ page }) => {
  await desktopFixture(page, { platform: 'windows', multipleProfiles: true });
  await page.goto('/');
  const rail = page.locator('.desktop-rail');
  const recents = rail.getByRole('button', { name: 'Recents', exact: true });
  expect((await rail.boundingBox())?.width).toBe(44);
  expect((await recents.boundingBox())?.width).toBe(32);
  expect((await recents.boundingBox())?.height).toBe(32);
  expect((await recents.locator('svg').boundingBox())?.width).toBe(18);
  await expect(rail.locator('img[src="/logo.svg"]')).toHaveCount(0);
  const account = rail.getByRole('button', { name: 'Accounts' });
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
    await expect(saved.getByRole('button', { name: 'Deselect Saved report.txt' })).toBeVisible();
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
  await expect(explorer.getByRole('button', { name: 'Deselect Photos report.txt' })).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Deselect Another report.txt' })).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Deselect Saved report.txt' })).toHaveCount(0);
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Photos', exact: true })).toBeVisible();
  await expect(explorer.getByRole('checkbox', { name: 'Select all files' })).not.toBeChecked();
});

test('Windows Recents can retry a failed source after moving files from another source', async ({ page }) => {
  const explorer = await openRecents(page, 'list', {
    desktopFolders: [{ id: 9, name: 'Photos' }, { id: 10, name: 'Archive' }],
    failFirstMoveFrom: 9,
  });
  for (const name of ['Saved report.txt', 'Photos report.txt', 'Another report.txt']) {
    await explorer.getByRole('button', { name: 'Select ' + name, exact: true }).click();
  }
  const moveToArchive = async () => {
    await explorer.getByRole('button', { name: 'Move to...', exact: true }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Archive', exact: true }).click();
  };
  await moveToArchive();
  const savedMove = { ownerId: '101', messageIds: [42], sourceFolderId: null, targetFolderId: 10 };
  const photosMove = { ownerId: '101', messageIds: [42, 43], sourceFolderId: 9, targetFolderId: 10 };
  const moves = async () => (await nativeCalls(page, 'cmd_move_files')).map(call => call.args);
  await expect.poll(moves).toEqual([savedMove, photosMove]);
  await expect(explorer.getByText('2 files selected')).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Deselect Saved report.txt' })).toHaveCount(0);
  await expect(explorer.getByRole('button', { name: 'Deselect Photos report.txt' })).toBeVisible();
  await expect(explorer.getByRole('button', { name: 'Deselect Another report.txt' })).toBeVisible();

  await moveToArchive();
  await expect.poll(moves).toEqual([savedMove, photosMove, photosMove]);
  await expect(explorer.getByText('2 files selected')).toHaveCount(0);
  await page.getByRole('group', { name: 'Archive', exact: true }).getByText('Archive', { exact: true }).click();
  for (const name of ['Saved report.txt', 'Photos report.txt', 'Another report.txt']) {
    await expect(explorer.getByRole('group', { name })).toBeVisible();
  }
});

test('Windows Recents keeps an in-progress move reserved when returning to an account', async ({ page }) => {
  const file = { id: 42, folder_id: null, type: 'file', size: 100, tags: [], encryption_state: 'plain' };
  await desktopFixture(page, {
    platform: 'windows', multipleProfiles: true, holdFirstMove: true,
    desktopFolders: [{ id: 9, name: 'Photos' }, { id: 10, name: 'Archive' }],
    tagFilesByOwner: { '101': [{ ...file, name: 'Alice report.txt' }], '202': [{ ...file, name: 'Bob report.txt' }] },
  });
  await page.goto('/');
  const switchTo = (owner: number) => page.evaluate(id => (window as any).__desktopTest.accountControl.select(id), owner);
  const explorer = page.getByTestId('file-explorer');
  const dialog = page.getByRole('dialog');
  const moveToArchive = async (name: string) => {
    const file = explorer.getByRole('group', { name });
    await file.getByText(name, { exact: true }).click();
    await explorer.getByRole('button', { name: 'Move to...', exact: true }).click();
    await dialog.getByRole('button', { name: 'Archive', exact: true }).click();
    await expect(dialog).toHaveCount(0);
  };
  const moves = async () => (await nativeCalls(page, 'cmd_move_files')).map(call => call.args.ownerId);
  await moveToArchive('Alice report.txt');
  await expect.poll(moves).toEqual(['101']);
  await switchTo(202);
  await moveToArchive('Bob report.txt');
  await expect.poll(moves).toEqual(['101', '202']);
  await expect(explorer.getByText('1 file selected')).toHaveCount(0);
  await switchTo(101);
  await moveToArchive('Alice report.txt');
  expect(await moves()).toEqual(['101', '202']);
  await page.evaluate(() => (window as any).__desktopTest.releaseMove());
  await page.getByRole('group', { name: 'Archive', exact: true }).getByText('Archive', { exact: true }).click();
  await expect(explorer.getByRole('group', { name: 'Alice report.txt' })).toBeVisible();
});

async function openFolder(page: Page, viewMode: 'list' | 'grid', theme = 'light') {
  await desktopFixture(page, {
    platform: 'windows',
    settings: { viewMode, fileSortField: 'name', fileSortDirection: 'asc' },
    desktopFiles: ['Report A.txt', 'Report B.txt', 'Schedule.txt'].map((name, index) => ({
      id: index + 1, key: '9:' + (index + 1), folder_id: 9, name, type: 'file',
      size: 100, tags: [], encryption_state: 'plain',
    })),
  });
  await page.addInitScript(value => localStorage.setItem('theme-preference', value), theme);
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Photos', exact: true })).toBeVisible();
  const explorer = page.getByTestId('file-explorer');
  await expect(explorer.getByRole('group', { name: 'Report A.txt' })).toBeVisible();
  return explorer;
}

for (const mode of ['list', 'grid'] as const) {
  test('Windows ' + mode + ' keeps the file viewport and items stationary during selection', async ({ page }) => {
    const explorer = await openFolder(page, mode);
    const first = explorer.getByRole('group', { name: 'Report A.txt' });
    const last = explorer.getByRole('group', { name: 'Schedule.txt' });
    const layout = () => Promise.all([explorer.boundingBox(), first.boundingBox(), last.boundingBox()]);
    const initial = await layout();
    await first.getByText('Report A.txt', { exact: true }).click();
    await expect(page.getByText('1 file selected', { exact: true })).toBeVisible();
    expect(await layout()).toEqual(initial);
    const all = explorer.getByRole('checkbox', { name: 'Select all files' });
    await expect(all).toBeChecked({ indeterminate: true });
    await last.getByRole('button', { name: 'Select Schedule.txt' }).click();
    await expect(explorer.getByText('2 files selected')).toBeVisible();
    await last.getByRole('button', { name: 'Deselect Schedule.txt' }).click();
    await expect(explorer.getByText('1 file selected')).toBeVisible();
    await all.click();
    await expect(all).toBeChecked();
    await expect(explorer.getByText('3 files selected')).toBeVisible();
    expect(await layout()).toEqual(initial);
    await explorer.click({ position: { x: 4, y: 120 } });
    await expect(all).not.toBeChecked();
    await expect(explorer.getByText('3 files selected')).toHaveCount(0);
    expect(await layout()).toEqual(initial);
    const search = page.locator('[data-file-search]');
    await search.fill('Report');
    await expect(last).toHaveCount(0);
    await all.click();
    await expect(explorer.getByText('2 files selected')).toBeVisible();
    await search.press('Escape');
    await expect(search).toHaveValue('Report');
    await expect(explorer.getByText('2 files selected')).toHaveCount(0);
  });
}

test('Windows delete confirmation identifies the files and cancels without losing selection', async ({ page }) => {
  const explorer = await openFolder(page, 'list');
  await explorer.getByText('Report A.txt', { exact: true }).click();
  await explorer.getByText('Report B.txt', { exact: true }).click({ modifiers: ['Shift'] });
  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Delete Files' });
  await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
  await expect(dialog.getByRole('listitem')).toHaveText(['Report A.txt', 'Report B.txt']);
  const background = await dialog.evaluate(node => getComputedStyle(node).backgroundColor);
  expect(background).toMatch(/^rgb\(2\d\d, 2\d\d, 2\d\d\)$/);
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await expect(explorer.getByText('2 files selected')).toBeVisible();
});

test('Windows dark confirmation closes on vault lock and the compact header remains usable when scrolled', async ({ page }) => {
  await page.setViewportSize({ width: 820, height: 520 });
  await desktopFixture(page, { platform: 'windows', tagDirectorySize: 120 });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  const explorer = page.getByTestId('file-explorer');
  const all = explorer.getByRole('checkbox', { name: 'Select all files' });
  await expect(all).toBeVisible();
  await explorer.evaluate(node => { node.scrollTop = 1800; });
  await expect(all).toBeInViewport({ ratio: 1 });
  await all.click();
  await expect(explorer.getByText('120 files selected')).toBeVisible();
  for (const name of ['Download', 'Move to...', 'Share', 'Clear', 'Delete']) {
    await expect(explorer.getByRole('button', { name, exact: true })).toBeInViewport({ ratio: 1 });
  }
  expect(await explorer.evaluate(node => node.scrollTop)).toBe(1800);
  await explorer.getByRole('button', { name: 'Delete', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Delete Files' });
  await expect(dialog.getByRole('listitem')).toHaveCount(120);
  await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
  await page.evaluate(() => (window as any).__desktopTest.emit('vault-locked', {}));
  await expect(dialog).toHaveCount(0);
});
