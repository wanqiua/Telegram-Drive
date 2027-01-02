import { expect, test, type Page } from '@playwright/test';
import { desktopFixture } from './desktop-fixture';

// Actual Dashboard, native inventory/tag events, sorting and rendered file rows.
const rows = (page: Page) => page.getByTestId('file-explorer').locator('[data-file-row]');
const labels = (page: Page) => rows(page).evaluateAll(elements => elements.map(element => element.getAttribute('aria-label')));

for (const field of ['name', 'size', 'date'] as const) {
  test('tag-only updates preserve ' + field + ' order while metadata changes reorder the actual file rows', async ({ page }) => {
    await desktopFixture(page, { settings: { fileSortField: field, fileSortDirection: 'asc' }, desktopFiles: [
      { id: 42, key: '9:42', folder_id: 9, name: 'Entry 2.bin', size: 30, created_at: '2019-01-01T00:00:00Z', tags: [], encryption_state: 'plain' },
      { id: 43, key: '9:43', folder_id: 9, name: 'Entry 10.bin', size: 10, created_at: '2020-01-01T00:00:00Z', tags: [], encryption_state: 'plain' },
      { id: 44, key: '9:44', folder_id: 9, name: 'Entry 1.bin', size: 20, created_at: '2018-01-01T00:00:00Z', tags: [], encryption_state: 'plain' },
    ] });
    await page.goto('/');
    await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
    const initial = field === 'size' ? ['Entry 10.bin', 'Entry 1.bin', 'Entry 2.bin'] : ['Entry 1.bin', 'Entry 2.bin', 'Entry 10.bin'];
    await expect.poll(() => labels(page)).toEqual(initial);
    await expect.poll(() => page.evaluate(() => (window as any).__desktopTest.tagValues.active)).toBe(0);
    await page.evaluate(() => {
      const state = (window as any).__desktopTest;
      state.tagValues.overrides['101'] = { '9:42': ['changed'] };
      state.emit('file-tag-values-changed', { ownerId: '101', keys: ['9:42'] });
    });
    await expect(page.getByRole('group', { name: 'Entry 2.bin', exact: true }).getByRole('button', { name: '#changed', exact: true })).toBeVisible();
    expect(await labels(page)).toEqual(initial);
    await page.evaluate(field => {
      const state = (window as any).__desktopTest;
      const item = state.remoteFiles.find((file: any) => file.id === 43);
      if (field === 'name') item.name = 'Entry 0.bin';
      else if (field === 'size') item.size = 40;
      else item.created_at = '2017-01-01T00:00:00Z';
      state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
    }, field);
    const changed = field === 'name' ? ['Entry 0.bin', 'Entry 1.bin', 'Entry 2.bin']
      : field === 'size' ? ['Entry 1.bin', 'Entry 2.bin', 'Entry 10.bin'] : ['Entry 10.bin', 'Entry 1.bin', 'Entry 2.bin'];
    await expect.poll(() => labels(page)).toEqual(changed);
    await expect(page.getByRole('group', { name: 'Entry 2.bin', exact: true }).getByRole('button', { name: '#changed', exact: true })).toBeVisible();
    await page.evaluate(() => {
      const state = (window as any).__desktopTest;
      state.tagValues.overrides['101'] = { '9:42': [] };
      state.emit('file-tag-values-changed', { ownerId: '101', keys: ['9:42'] });
    });
    await expect(page.getByRole('group', { name: 'Entry 2.bin', exact: true }).getByRole('button', { name: '#changed', exact: true })).toHaveCount(0);
    expect(await labels(page)).toEqual(changed);
  });
}

test('a completed tag batch is displayed while other physical IPC reads remain pending', async ({ page }) => {
  const files = Array.from({ length: 1100 }, (_, index) => ({ id: index + 1, key: '9:' + (index + 1), folder_id: 9,
    name: 'Progressive ' + String(index + 1).padStart(6, '0') + '.bin', size: index + 1, tags: [], encryption_state: 'plain' }));
  await desktopFixture(page, { desktopFiles: files, holdTagValues: true });
  await page.addInitScript(() => { (window as any).__desktopTest.tagValues.overrides['101'] = { '9:1': ['available_now'] }; });
  await page.goto('/');
  try {
    await expect(page.getByRole('group', { name: 'Progressive 000001.bin', exact: true })).toBeVisible();
    await expect.poll(() => page.evaluate(() => (window as any).__desktopTest.tagValues.active)).toBe(2);
    await page.evaluate(() => {
      const tags = (window as any).__desktopTest.tagValues;
      const request = tags.requests.find((request: any) => request.keys.includes('9:1'));
      if (!request?.release) throw new Error('The first actual tag batch is not pending');
      request.release();
    });
    await expect(page.getByRole('group', { name: 'Progressive 000001.bin', exact: true }).getByRole('button', { name: '#available_now', exact: true })).toBeVisible();
    const snapshot = await page.evaluate(() => {
      const tags = (window as any).__desktopTest.tagValues;
      return { active: tags.active, pending: tags.requests.filter((request: any) => request.completedAt === undefined).length, maxActive: tags.maxActive };
    });
    expect(snapshot.active).toBeGreaterThan(0);
    expect(snapshot.pending).toBeGreaterThan(0);
    expect(snapshot.maxActive).toBeLessThanOrEqual(2);
  } finally { await page.evaluate(() => { const tags = (window as any).__desktopTest.tagValues; tags.hold = false; tags.releaseAll(); }); }
});
