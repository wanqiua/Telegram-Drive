import { expect, test } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';

// Real Dashboard and transfer controls; only the durable engine IPC is controlled.
test('upload cooldown stays distinct from offline waiting across reload and owner-scoped cancellation', async ({ page }) => {
  await desktopFixture(page, { populatedTransfers: true, persistTransfersAcrossReload: true, transfers: [
    { id: 'cooldown-upload', direction: 'upload', kind: 'local_upload', status: 'cooldown', filename: 'Telegram wait.bin', path: '/fixture/Telegram wait.bin', retryAt: Date.now() + 60000, errorCategory: 'rate_limit' },
    { id: 'network-upload', direction: 'upload', kind: 'local_upload', status: 'waiting_for_network', filename: 'Network wait.bin', path: '/fixture/Network wait.bin', errorCategory: 'network' },
    { id: 'foreign-upload', ownerId: '202', direction: 'upload', kind: 'local_upload', status: 'cooldown', filename: 'Foreign wait.bin', path: '/fixture/Foreign wait.bin' },
  ] });
  await page.goto('/');
  const cooled = page.getByTestId('transfer-row-cooldown-upload');
  const network = page.getByTestId('transfer-row-network-upload');
  await expect(cooled).toContainText('Waiting for Telegram');
  await expect(network).toContainText('Waiting for connection');
  await expect(page.getByTestId('transfer-row-foreign-upload')).toHaveCount(0);
  await page.reload();
  await expect(cooled).toContainText('Waiting for Telegram');
  await expect(network).toContainText('Waiting for connection');
  await cooled.getByRole('button', { name: 'Cancel Telegram wait.bin', exact: true }).click();
  await expect(cooled).toContainText('Cancelled');
  expect((await nativeCalls(page, 'cmd_transfer_cancel')).at(-1)?.args).toEqual({ id: 'cooldown-upload', ownerId: '101' });
  const foreign = await page.evaluate(() => (window as any).__desktopTest.jobs.find((job: any) => job.id === 'foreign-upload'));
  expect(foreign.status).toBe('cooldown');
});

test('desktop migration retains legacy cooldown recovery without a frontend executor', async ({ page }) => {
  await desktopFixture(page, { persistTransfersAcrossReload: true, legacyUploadQueue: [
    { id: 'legacy-cooldown', ownerId: '101', path: '/fixture/Legacy cooldown.bin', folderId: 9, status: 'cooldown', retryAt: 1797940000000 },
  ] });
  await page.goto('/');
  await expect.poll(async () => (await nativeCalls(page, 'cmd_transfer_enqueue_many')).length).toBe(1);
  expect((await nativeCalls(page, 'cmd_transfer_enqueue_many'))[0].args.requests[0]).toMatchObject({ id: 'legacy-cooldown', ownerId: '101', initialStatus: 'cooldown', retryAt: 1797940000000 });
  for (const command of ['cmd_upload_file', 'cmd_upload_encrypted_file', 'cmd_upload_from_url', 'cmd_download_file', 'cmd_cancel_transfer']) expect(await nativeCalls(page, command)).toHaveLength(0);
});

test('desktop download migration retains the legacy cooldown deadline', async ({ page }) => {
  await desktopFixture(page, { legacyDownloadQueue: [
    { id: 'legacy-download-cooldown', ownerId: '101', messageId: 41, filename: 'Download cooldown.bin', folderId: 9, savePath: '/fixture/Download cooldown.bin', status: 'cooldown', retryAt: 1797940000000 },
  ] });
  await page.goto('/');
  await expect.poll(async () => (await nativeCalls(page, 'cmd_transfer_enqueue_many')).length).toBe(1);
  expect((await nativeCalls(page, 'cmd_transfer_enqueue_many'))[0].args.requests[0]).toMatchObject({ id: 'legacy-download-cooldown', direction: 'download', initialStatus: 'cooldown', retryAt: 1797940000000 });
  expect(await nativeCalls(page, 'cmd_download_file')).toHaveLength(0);
});
