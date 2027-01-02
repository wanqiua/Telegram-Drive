import { expect, test } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';
test('common tags, bulk caption edits and tag classification remain available after restart', async ({ page }) => {
  await desktopFixture(page, { workspaceFiles: [
    { id: 42, key: '9:42', folder_id: 9, folderName: 'Photos', name: 'Film.mp4', size: 1000, tags: ['existing'], collectionIds: [], encryption_state: 'plain' },
    { id: 43, key: '9:43', folder_id: 9, folderName: 'Photos', name: 'Private.bin', size: 1000, tags: [], collectionIds: [], encryption_state: 'encrypted_locked' },
  ] });
  await page.goto('/');
  await page.getByRole('button', { name: 'Your library', exact: true }).click();
  const hub = page.getByTestId('workspace-hub');
  const tags = hub.getByRole('region', { name: 'Tags', exact: true });
  await hub.getByRole('button', { name: 'Common tags', exact: true }).click();
  await hub.getByLabel('Tag name', { exact: true }).first().fill('电影');
  await tags.getByRole('button', { name: 'Add tag', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_save_common_tags')).length).toBe(1);
  await hub.getByRole('button', { name: 'Select results', exact: true }).click();
  await tags.getByLabel('Enter tags, separated by spaces', { exact: true }).fill('#电影 #收藏');
  await tags.getByRole('button', { name: 'Add tag', exact: true }).last().click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_edit_file_tags')).length).toBe(1);
  const edits = (await nativeCalls(page, 'cmd_edit_file_tags'))[0].args.edits;
  expect(edits.find((v: any) => v.key === '9:42')).toMatchObject({ sync: true, add: ['电影', '收藏'] });
  expect(edits.find((v: any) => v.key === '9:43')).toMatchObject({ sync: false, allowProtected: false });
  await tags.getByRole('button', { name: '#电影 2', exact: true }).click();
  await expect(hub.locator('[data-file-key]')).toHaveCount(2);
  await page.reload();
  await page.getByRole('button', { name: 'Your library', exact: true }).click();
  await expect(hub.getByRole('button', { name: '#电影 2', exact: true })).toBeVisible();
  await hub.getByRole('button', { name: 'Untagged', exact: true }).click();
  await expect(hub.locator('[data-file-key]')).toHaveCount(0);
});
