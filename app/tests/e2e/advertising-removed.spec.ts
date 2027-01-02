import { expect, test } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';

test('a user reaches the drive without advertising or author-service requests', async ({ page }) => {
  const advertisingRequests: string[] = [];
  const authorServiceRequests: string[] = [];
  page.on('request', request => {
    const url = new URL(request.url());
    if (url.hostname === 'www.highperformanceformat.com' || url.hostname === 'www.effectivecpmnetwork.com') {
      advertisingRequests.push(request.url());
    }
    if (url.hostname === 'github.com' || url.hostname === 'telegram-drive.com' || url.hostname === 'www.cameronamer.com') {
      authorServiceRequests.push(request.url());
    }
  });

  await desktopFixture(page);
  await page.goto('/');

  await expect(page.getByText('Holiday folder photo.jpg', { exact: true })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByRole('dialog', { name: /advertisement/i })).toHaveCount(0);
  await expect(page.getByRole('complementary', { name: /advertisement/i })).toHaveCount(0);
  await expect(page.locator('iframe[src*="ad-banner"], iframe[src*="ad-script"]')).toHaveCount(0);
  expect(advertisingRequests).toEqual([]);
  expect(authorServiceRequests).toEqual([]);
  expect(await nativeCalls(page, 'plugin:shell|open')).toHaveLength(0);
});
