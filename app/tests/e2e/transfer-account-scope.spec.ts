import { expect, test, type Page } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Full application/provider tree, with only native IPC and dialogs controlled.
// These journeys do not establish live Telegram or Android device acceptance.
async function selectAccount(page: Page, owner: number) {
  await page.evaluate(owner => (window as any).__desktopTest.accountControl.select(owner), owner);
  await expect(page.getByText(owner === 101 ? 'secret-a.pdf' : 'work-b.pdf', { exact: true })).toBeVisible();
}

test('an unverified account does not subscribe, read, configure or migrate its transfer queues', async ({ page }) => {
  await desktopFixture(page, { multipleProfiles: true, holdAccount: true });
  await page.goto('/');
  await expect(page.getByRole('button', { name: 'Preferences', exact: true })).toBeVisible();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_workspace_account')).length).toBeGreaterThan(0);
  const calls = await page.evaluate(() => (window as any).__desktopTest.calls);
  expect(calls.filter((call: any) => ['cmd_transfer_list', 'cmd_transfer_set_limits', 'cmd_transfer_enqueue_many'].includes(call.command))).toEqual([]);
  expect(calls.filter((call: any) => call.command === 'plugin:event|listen' && /^transfer-(upserted|removed)$/.test(call.args.event))).toEqual([]);
  expect(calls.filter((call: any) => call.command === 'plugin:store|get' && ['uploadQueue', 'downloadQueue'].includes(call.args.key))).toEqual([]);
  await page.evaluate(() => (window as any).__desktopTest.releaseAccount());
  await expect(page.getByText('secret-a.pdf', { exact: true })).toBeVisible();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_transfer_list')).length).toBeGreaterThan(0);
});

test('late lists and transfer events from the first A visit do not replace the A to B to A queue', async ({ page }) => {
  await desktopFixture(page, { multipleProfiles: true, populatedTransfers: true, holdTransferLists: true });
  await page.goto('/');
  await expect(page.getByText('secret-a.pdf', { exact: true })).toBeVisible();
  await expect.poll(() => page.evaluate(() => (window as any).__desktopTest.heldTransferLists.filter((list: any) => list.owner === '101').length)).toBeGreaterThan(0);
  await selectAccount(page, 202);
  await expect(page.getByTestId('transfer-row-upload-active')).toHaveCount(0);
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.holdTransferLists = false;
    state.jobs = [{ ...state.jobs[0], id: 'current-a', filename: 'Current A.bin', path: '/fixture/Current A.bin', revision: 10 }];
  });
  await selectAccount(page, 101);
  await expect(page.getByTestId('transfer-row-current-a')).toBeVisible();
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    state.releaseTransferLists('101');
    state.releaseTransferLists('202');
    state.emit('transfer-upserted', { ...state.jobs[0], ownerId: '202', id: 'foreign-late' });
    state.emit('transfer-upserted', { ...state.jobs[0], filename: 'Stale A.bin', path: '/fixture/Stale A.bin', revision: 1 });
  });
  await expect(page.getByTestId('transfer-row-current-a')).toContainText('Current A.bin');
  await expect(page.getByTestId('transfer-row-upload-active')).toHaveCount(0);
  await expect(page.getByTestId('transfer-row-foreign-late')).toHaveCount(0);
});

test('desktop recovery migrates only verified current-owner rows and retains foreign and ownerless history', async ({ page }) => {
  await desktopFixture(page, { multipleProfiles: true, legacyUploadQueue: [
    { id: 'legacy-a', ownerId: '101', path: '/fixture/A.bin', folderId: 9, status: 'paused' },
    { id: 'legacy-b', ownerId: '202', path: '/fixture/B.bin', folderId: 9, status: 'paused' },
    { id: 'legacy-unknown', path: '/fixture/unknown.bin', folderId: 9, status: 'paused' },
  ] });
  await page.goto('/');
  await expect(page.getByText('secret-a.pdf', { exact: true })).toBeVisible();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_transfer_enqueue_many')).length).toBeGreaterThan(0);
  const requests = (await nativeCalls(page, 'cmd_transfer_enqueue_many')).flatMap((call: any) => call.args.requests);
  expect(requests.map((request: any) => request.id)).toEqual(['legacy-a']);
  const remaining = await page.evaluate(() => (window as any).__desktopTest.stores['config.json'].uploadQueue);
  expect(remaining.map((item: any) => item.id)).toEqual(['legacy-b', 'legacy-unknown']);
});

test('an old-account download restore dialog cannot enqueue or rewrite queues after switching away and back', async ({ page }) => {
  await desktopFixture(page, { multipleProfiles: true, holdSaveDialog: true, legacyDownloadQueue: [
    { id: 'dialog-a', ownerId: '101', messageId: 77, filename: 'A.pdf', folderId: null, status: 'paused' },
  ] });
  await page.goto('/');
  await expect(page.getByText('secret-a.pdf', { exact: true })).toBeVisible();
  await expect.poll(async () => (await nativeCalls(page, 'plugin:dialog|save')).length).toBeGreaterThan(0);
  await selectAccount(page, 202);
  await selectAccount(page, 101);
  // The returning A mount may legitimately open its own recovery dialog.
  // Release only the old request; its response must not authorize that mount.
  await expect.poll(async () => (await nativeCalls(page, 'plugin:dialog|save')).length).toBe(2);
  await page.evaluate(() => (window as any).__desktopTest.releaseSaveDialog());
  await expect.poll(async () => (await nativeCalls(page, 'cmd_transfer_list')).length).toBeGreaterThan(0);
  expect(await nativeCalls(page, 'cmd_transfer_enqueue_many')).toEqual([]);
  const history = await page.evaluate(() => (window as any).__desktopTest.stores['config.json'].downloadQueue);
  expect(history.map((item: any) => item.id)).toEqual(['dialog-a']);
});

test('a delayed completed-download tip belongs to the account that received the completion event', async ({ page }) => {
  await desktopFixture(page, { multipleProfiles: true, populatedTransfers: true });
  await page.goto('/');
  await expect(page.getByTestId('transfer-row-download-active')).toBeVisible();
  await page.clock.install();
  await page.evaluate(() => {
    const state = (window as any).__desktopTest;
    const job = state.jobs.find((item: any) => item.id === 'download-active');
    Object.assign(job, { status: 'completed', revision: job.revision + 1 });
    state.emit('transfer-upserted', { ...job });
  });
  await expect(page.locator('[data-sonner-toast]').filter({ hasText: 'Fixture download.bin' })).toBeVisible();
  await page.evaluate(() => (window as any).__desktopTest.accountControl.select(202));
  await expect(page.getByText('work-b.pdf', { exact: true })).toBeVisible();
  await page.clock.runFor(1000);
  await expect(page.locator('[data-sonner-toast]').filter({ hasText: 'WebDAV' })).toHaveCount(0);
});
