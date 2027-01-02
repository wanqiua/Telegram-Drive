import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { writeFile } from 'node:fs/promises';
import { desktopFixture, nativeCalls, openSettings } from './desktop-fixture';

// Real Dashboard, React providers, file filtering, tag editor and user gestures.
// Native/Telegram replies are controlled; no Hook is mounted in isolation.
const row = (page: Page, name: string) => page.getByRole('group', { name, exact: true });
async function tagSnapshot(page: Page) {
  return page.evaluate(() => {
    const tags = (window as any).__desktopTest.tagValues;
    return { active: tags.active, maxActive: tags.maxActive, requests: tags.requests.map((request: any) => ({
      ownerId: request.ownerId, keys: request.keys, values: request.values,
      startedAt: request.startedAt, completedAt: request.completedAt,
    })) };
  });
}
async function releaseTags(page: Page) {
  await page.evaluate(() => { const tags = (window as any).__desktopTest.tagValues; tags.hold = false; tags.releaseAll(); });
}
async function attachTags(page: Page, info: TestInfo) {
  const file = info.outputPath('tag-ipc-observations.json');
  await writeFile(file, JSON.stringify(await tagSnapshot(page), null, 2));
  await info.attach('tag-ipc-observations', { path: file, contentType: 'application/json' });
}
async function editTags(page: Page, name: string) {
  await row(page, name).locator('bdi').first().click({ button: 'right' });
  await page.getByRole('button', { name: 'Edit tags', exact: true }).click();
  return page.getByRole('dialog', { name: 'Edit tags', exact: true });
}
async function openTagFilter(page: Page) {
  const filter = page.getByTestId('desktop-tag-filter');
  if (!(await filter.isVisible())) {
    await page.getByTestId('toggle-tag-filter').click();
  }
  return filter;
}

for (const size of [10_000, 50_000]) {
  test('a ' + size + '-file directory uses two bounded tag reads and unrelated UI changes add no IPC', async ({ page }, info) => {
    await desktopFixture(page, { tagDirectorySize: size });
    await page.goto('/');
    await expect(row(page, 'Directory 000001.bin')).toBeVisible();
    await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
    const before = (await tagSnapshot(page)).requests.length;
    await page.evaluate(() => { (window as any).__desktopTest.tagValues.hold = true; });
    try {
      await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
      await expect(page.getByRole('heading', { name: 'Photos', exact: true })).toBeVisible();
      await expect.poll(async () => (await tagSnapshot(page)).active).toBe(2);
      expect((await tagSnapshot(page)).requests.slice(before).every(request => request.keys.length <= 500)).toBe(true);
      await releaseTags(page);
      await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
      await expect.poll(async () => {
        const requests = (await tagSnapshot(page)).requests.slice(before);
        return new Set(requests.flatMap(request => request.keys)).size;
      }).toBe(size);
      await expect(row(page, 'Directory 000001.bin').getByRole('button', { name: '#sample', exact: true })).toBeVisible();
      const ready = await tagSnapshot(page);
      expect(ready.maxActive).toBe(2);
      const count = ready.requests.length;
      await openSettings(page);
      await expect(page.getByRole('dialog')).toBeVisible();
      await page.keyboard.press('Escape');
      await row(page, 'Directory 000001.bin').locator('bdi').first().click();
      await (await openTagFilter(page)).getByLabel('Tags Search files...').fill('sample');
      await expect(page.getByTestId('desktop-tag-filter').getByRole('button', { name: '#sample', exact: true })).toBeVisible();
      await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
      expect((await tagSnapshot(page)).requests.length).toBe(count);
    } finally { await releaseTags(page); await attachTags(page, info); }
  });
}

test('changing one member in an equal-size folder reuses the other stable tag batches', async ({ page }, info) => {
  await desktopFixture(page, { tagDirectorySize: 1_100 });
  await page.goto('/');
  await expect(row(page, 'Directory 000001.bin')).toBeVisible();
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect.poll(async () => new Set((await tagSnapshot(page)).requests.flatMap(request => request.keys)).size).toBe(1_100);
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  const before = (await tagSnapshot(page)).requests.length;
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    const last = state.remoteFiles.at(-1);
    state.remoteFiles[state.remoteFiles.length - 1] = { ...last, id: 1_101, key: '9:1101', name: 'Replacement tagged.bin', tags: ['replacement'] };
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  await expect((await openTagFilter(page)).getByRole('button', { name: '#replacement', exact: true })).toBeVisible();
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  const newRequests = (await tagSnapshot(page)).requests.slice(before);
  expect(newRequests).toHaveLength(1);
  expect(newRequests[0].keys).toContain('9:1101');
  expect(newRequests[0].keys).not.toContain('9:1100');
  expect(newRequests[0].keys.length).toBeLessThanOrEqual(500);
  await attachTags(page, info);
});

test('removing the final tag publishes an empty array and untagged filtering survives bulk edits and refresh', async ({ page }, info) => {
  await desktopFixture(page, { desktopFiles: [
    { id: 42, key: '9:42', folder_id: 9, name: 'First tagged.bin', size: 100, file_ext: 'bin', tags: ['old'], encryption_state: 'plain' },
    { id: 43, key: '9:43', folder_id: 9, name: 'Second tagged.bin', size: 101, file_ext: 'bin', tags: ['old'], encryption_state: 'plain' },
  ] });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(row(page, 'First tagged.bin').getByRole('button', { name: '#old', exact: true })).toBeVisible();
  const editor = await editTags(page, 'First tagged.bin');
  await editor.getByRole('button', { name: 'Remove tag #old', exact: true }).click();
  await expect(row(page, 'First tagged.bin').getByRole('button', { name: '#old', exact: true })).toHaveCount(0);
  await editor.getByRole('button', { name: 'Close', exact: true }).click();
  expect((await nativeCalls(page, 'cmd_edit_file_tags')).at(-1)?.args.edits).toEqual([{ key: '9:42', add: [], remove: ['old'], sync: true, allowProtected: false }]);
  expect((await tagSnapshot(page)).requests.some(request => request.values['9:42']?.length === 0)).toBe(true);
  const filter = await openTagFilter(page);
  await filter.getByRole('button', { name: 'Untagged', exact: true }).click();
  await expect(row(page, 'First tagged.bin')).toBeVisible();
  await expect(row(page, 'Second tagged.bin')).toHaveCount(0);
  await filter.getByRole('button', { name: 'All', exact: true }).click();
  await row(page, 'First tagged.bin').locator('bdi').first().click({ modifiers: ['Control'] });
  await row(page, 'Second tagged.bin').locator('bdi').first().click({ modifiers: ['Control'] });
  await row(page, 'First tagged.bin').locator('bdi').first().click({ button: 'right' });
  await page.getByRole('button', { name: 'Edit tags', exact: true }).click();
  await editor.getByLabel('Enter tags, separated by spaces', { exact: true }).fill('new');
  await editor.getByRole('button', { name: 'Add tag', exact: true }).click();
  await expect(row(page, 'First tagged.bin').getByRole('button', { name: '#new', exact: true })).toBeVisible();
  await expect(row(page, 'Second tagged.bin').getByRole('button', { name: '#new', exact: true })).toBeVisible();
  await editor.getByRole('button', { name: 'Close', exact: true }).click();
  await page.reload();
  await expect(row(page, 'First tagged.bin').getByRole('button', { name: '#new', exact: true })).toBeVisible();
  await (await openTagFilter(page)).getByRole('button', { name: 'Untagged', exact: true }).click();
  await expect(row(page, 'First tagged.bin')).toHaveCount(0);
  await expect(row(page, 'Second tagged.bin')).toHaveCount(0);
  await attachTags(page, info);
});

test('a held old membership response cannot restore a tag removed by a newer edit', async ({ page }, info) => {
  await desktopFixture(page, { desktopFiles: [
    { id: 42, key: '9:42', folder_id: 9, name: 'Keep identity.bin', size: 100, file_ext: 'bin', tags: ['old'], encryption_state: 'plain' },
    { id: 43, key: '9:43', folder_id: 9, name: 'Replace identity.bin', size: 101, file_ext: 'bin', tags: [], encryption_state: 'plain' },
  ] });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(row(page, 'Keep identity.bin').getByRole('button', { name: '#old', exact: true })).toBeVisible();
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.tagValues.hold = true;
    state.remoteFiles[1] = { ...state.remoteFiles[1], id: 44, key: '9:44', name: 'New identity.bin' };
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  try {
    await expect.poll(async () => (await tagSnapshot(page)).active).toBeGreaterThan(0);
    const editor = await editTags(page, 'Keep identity.bin');
    await page.evaluate(() => { (window as any).__desktopTest.tagValues.hold = false; });
    await editor.getByRole('button', { name: 'Remove tag #old', exact: true }).click();
    await expect(row(page, 'Keep identity.bin').getByRole('button', { name: '#old', exact: true })).toHaveCount(0);
    await releaseTags(page);
    await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
    await editor.getByRole('button', { name: 'Close', exact: true }).click();
    await expect(row(page, 'Keep identity.bin').getByRole('button', { name: '#old', exact: true })).toHaveCount(0);
    await (await openTagFilter(page)).getByRole('button', { name: 'Untagged', exact: true }).click();
    await expect(row(page, 'Keep identity.bin')).toBeVisible();
  } finally { await releaseTags(page); await attachTags(page, info); }
});

test('an omitted key preserves known tags while an explicit empty result clears them after inventory changes', async ({ page }, info) => {
  await desktopFixture(page, { desktopFiles: [
    { id: 42, key: '9:42', folder_id: 9, name: 'Known tags.bin', size: 100, file_ext: 'bin', tags: ['keep'], encryption_state: 'plain' },
    { id: 43, key: '9:43', folder_id: 9, name: 'Changing member.bin', size: 101, file_ext: 'bin', tags: [], encryption_state: 'plain' },
  ] });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(row(page, 'Known tags.bin').getByRole('button', { name: '#keep', exact: true })).toBeVisible();
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  const before = (await tagSnapshot(page)).requests.length;
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.tagValues.omitted['101'] = ['9:42'];
    state.remoteFiles[1] = { ...state.remoteFiles[1], id: 44, key: '9:44' };
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  await expect.poll(async () => (await tagSnapshot(page)).requests.length).toBeGreaterThan(before);
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  expect((await tagSnapshot(page)).requests.slice(before).every(request => !Object.hasOwn(request.values, '9:42'))).toBe(true);
  await expect(row(page, 'Known tags.bin').getByRole('button', { name: '#keep', exact: true })).toBeVisible();
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.tagValues.omitted['101'] = [];
    state.tagValues.overrides['101'] = { '9:42': [] };
    state.remoteFiles[1] = { ...state.remoteFiles[1], id: 45, key: '9:45' };
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  await expect(row(page, 'Known tags.bin').getByRole('button', { name: '#keep', exact: true })).toHaveCount(0);
  expect((await tagSnapshot(page)).requests.some(request => Object.hasOwn(request.values, '9:42') && request.values['9:42'].length === 0)).toBe(true);
  await (await openTagFilter(page)).getByRole('button', { name: 'Untagged', exact: true }).click();
  await expect(row(page, 'Known tags.bin')).toBeVisible();
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.remoteFiles = state.remoteFiles.filter((file: any) => file.key !== '9:42');
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  await expect(row(page, 'Known tags.bin')).toHaveCount(0);
  await attachTags(page, info);
});

test('complete file keys isolate equal message IDs across folders and accounts, including a late old reply', async ({ page }, info) => {
  await desktopFixture(page, { multipleProfiles: true, tagFilesByOwner: {
    '101': [
      { id: 42, key: '9:42', folder_id: 9, name: 'A folder.bin', size: 100, file_ext: 'bin', tags: ['folder_a'], encryption_state: 'plain' },
      { id: 42, key: 'saved:42', folder_id: null, name: 'A saved.bin', size: 101, file_ext: 'bin', tags: ['saved_a'], encryption_state: 'plain' },
    ],
    '202': [{ id: 42, key: 'saved:42', folder_id: null, name: 'B saved.bin', size: 101, file_ext: 'bin', tags: ['saved_b'], encryption_state: 'plain' }],
  } });
  await page.goto('/');
  await expect(row(page, 'A folder.bin').getByRole('button', { name: '#folder_a', exact: true })).toBeVisible();
  await expect(row(page, 'A saved.bin').getByRole('button', { name: '#saved_a', exact: true })).toBeVisible();
  expect((await tagSnapshot(page)).requests.some(request => request.keys.includes('9:42') && request.keys.includes('saved:42'))).toBe(true);
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.tagValues.hold = true;
    state.remoteFiles.push({ id: 43, key: 'saved:43', folder_id: null, name: 'Held A.bin', size: 10, tags: ['held_a'], file_ext: 'bin', encryption_state: 'plain' });
  });
  await page.getByRole('button', { name: 'Saved Messages', exact: true }).click();
  try {
    await expect.poll(async () => (await tagSnapshot(page)).active).toBeGreaterThan(0);
    await page.evaluate(() => { const state = (window as any).__desktopTest; state.tagValues.hold = false; state.accountControl.select(202); });
    await expect(row(page, 'B saved.bin').getByRole('button', { name: '#saved_b', exact: true })).toBeVisible();
    await releaseTags(page);
    await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
    await expect(row(page, 'B saved.bin').getByRole('button', { name: '#saved_a', exact: true })).toHaveCount(0);
    await expect(row(page, 'A saved.bin')).toHaveCount(0);
    await expect(row(page, 'A folder.bin')).toHaveCount(0);
    expect((await tagSnapshot(page)).requests.some(request => request.ownerId === '202' && request.keys.includes('saved:42'))).toBe(true);
  } finally { await releaseTags(page); await attachTags(page, info); }
});

test('switching accounts shares two physical tag IPC slots until old native requests settle', async ({ page }, info) => {
  const files = (owner: string) => Array.from({ length: 1_100 }, (_, index) => ({
    id: index + 1, key: 'saved:' + (index + 1), folder_id: null,
    name: (owner === '101' ? 'A ' : 'B ') + String(index + 1).padStart(6, '0') + '.bin',
    size: index + 100, file_ext: 'bin', tags: [owner === '101' ? 'owner_a' : 'owner_b'], encryption_state: 'plain',
  }));
  await desktopFixture(page, { multipleProfiles: true, holdTagValues: true, tagFilesByOwner: { '101': files('101'), '202': files('202') } });
  await page.goto('/');
  try {
    await expect(row(page, 'A 000001.bin')).toBeVisible();
    await expect.poll(async () => (await tagSnapshot(page)).active).toBe(2);
    const heldA = await tagSnapshot(page);
    expect(heldA.requests).toHaveLength(2);
    expect(heldA.requests.every(request => request.ownerId === '101' && request.completedAt === undefined)).toBe(true);
    await page.evaluate(() => { (window as any).__desktopTest.accountControl.select(202); });
    await expect(page.getByRole('button', { name: /^Accounts.*Bob/ })).toBeVisible();
    await expect(row(page, 'B 000001.bin')).toBeVisible();
    await expect(row(page, 'A 000001.bin')).toHaveCount(0);
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    const blockedB = await tagSnapshot(page);
    expect(blockedB.maxActive).toBeLessThanOrEqual(2);
    expect(blockedB.active).toBe(2);
    expect(blockedB.requests.filter(request => request.ownerId === '202')).toHaveLength(0);
    expect(blockedB.requests.filter(request => request.ownerId === '101').every(request => request.completedAt === undefined)).toBe(true);
    await releaseTags(page);
    await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
    await expect.poll(async () => new Set((await tagSnapshot(page)).requests.filter(request => request.ownerId === '202').flatMap(request => request.keys)).size).toBe(1_100);
    expect((await tagSnapshot(page)).maxActive).toBe(2);
    await expect(row(page, 'B 000001.bin').getByRole('button', { name: '#owner_b', exact: true })).toBeVisible();
    await expect(row(page, 'B 000001.bin').getByRole('button', { name: '#owner_a', exact: true })).toHaveCount(0);
  } finally { await releaseTags(page); await attachTags(page, info); }
});

test('one inventory event can replace a member and refresh an unchanged file whose remote tags changed', async ({ page }, info) => {
  await desktopFixture(page, { tagDirectorySize: 1_100 });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(row(page, 'Directory 000001.bin').getByRole('button', { name: '#sample', exact: true })).toBeVisible();
  await expect.poll(async () => new Set((await tagSnapshot(page)).requests.flatMap(request => request.keys)).size).toBe(1_100);
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  const before = (await tagSnapshot(page)).requests.length;
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    // Native FileMetadata does not contain tags. Only the independent tag
    // command changes its response for the existing file; metadata is identical.
    state.tagValues.overrides['101'] = { '9:901': ['remote_changed'] };
    state.remoteFiles[state.remoteFiles.length - 1] = { ...state.remoteFiles.at(-1), id: 1_101, key: '9:1101' };
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  try {
    await expect.poll(async () => (await tagSnapshot(page)).requests.slice(before).some(request => request.keys.includes('9:1101'))).toBe(true);
    await expect((await openTagFilter(page)).getByRole('button', { name: '#remote_changed', exact: true })).toBeVisible();
    await page.getByTestId('desktop-tag-filter').getByRole('button', { name: '#remote_changed', exact: true }).click();
    await expect(row(page, 'Directory 000901.bin').getByRole('button', { name: '#remote_changed', exact: true })).toBeVisible();
    await expect(row(page, 'Directory 000901.bin').getByRole('button', { name: '#sample', exact: true })).toHaveCount(0);
  } finally { await attachTags(page, info); }
});

test('a missing tag reply retains previously read tags when native metadata has no tag field', async ({ page }, info) => {
  await desktopFixture(page, { desktopFiles: [
    { id: 42, key: '9:42', folder_id: 9, name: 'Tagless metadata.bin', size: 100, file_ext: 'bin', encryption_state: 'plain' },
    { id: 43, key: '9:43', folder_id: 9, name: 'Other metadata.bin', size: 101, file_ext: 'bin', encryption_state: 'plain' },
  ] });
  await page.addInitScript(() => {
    (window as any).__desktopTest.tagValues.overrides['101'] = { '9:42': ['keep'] };
  });
  await page.goto('/');
  await page.getByRole('group', { name: 'Photos', exact: true }).getByText('Photos', { exact: true }).click();
  await expect(row(page, 'Tagless metadata.bin').getByRole('button', { name: '#keep', exact: true })).toBeVisible();
  await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
  const before = (await tagSnapshot(page)).requests.length;
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.tagValues.omitted['101'] = ['9:42'];
    state.remoteFiles[1] = { ...state.remoteFiles[1], id: 44, key: '9:44' };
    state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
  });
  try {
    await expect.poll(async () => (await tagSnapshot(page)).requests.length).toBeGreaterThan(before);
    await expect.poll(async () => (await tagSnapshot(page)).active).toBe(0);
    const changed = (await tagSnapshot(page)).requests.slice(before);
    expect(changed.some(request => request.keys.includes('9:42') && !Object.hasOwn(request.values, '9:42'))).toBe(true);
    await expect(row(page, 'Tagless metadata.bin').getByRole('button', { name: '#keep', exact: true })).toBeVisible();
    const filter = await openTagFilter(page);
    await filter.getByRole('button', { name: 'Untagged', exact: true }).click();
    await expect(row(page, 'Tagless metadata.bin')).toHaveCount(0);
    await filter.getByRole('button', { name: 'All', exact: true }).click();
    await page.evaluate(() => {
      const state = (window as any).__desktopTest;
      state.tagValues.omitted['101'] = [];
      state.tagValues.overrides['101'] = { '9:42': [] };
      state.remoteFiles[1] = { ...state.remoteFiles[1], id: 45, key: '9:45' };
      state.emit('file-inventory-changed', { ownerId: '101', folderId: 9 });
    });
    await expect(row(page, 'Tagless metadata.bin').getByRole('button', { name: '#keep', exact: true })).toHaveCount(0);
    expect((await tagSnapshot(page)).requests.some(request => Object.hasOwn(request.values, '9:42') && request.values['9:42'].length === 0)).toBe(true);
    await filter.getByRole('button', { name: 'Untagged', exact: true }).click();
    await expect(row(page, 'Tagless metadata.bin')).toBeVisible();
  } finally { await attachTags(page, info); }
});
