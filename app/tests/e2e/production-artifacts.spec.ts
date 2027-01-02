import { expect, test } from '@playwright/test';
import { desktopFixture, openSettings } from './desktop-fixture';

test('the desktop journey loads compiled assets and opens its production settings', async ({ page }) => {
  const requests: string[] = [];
  page.on('request', request => requests.push(new URL(request.url()).pathname));
  await desktopFixture(page);
  await page.goto('/');
  await expect(page.getByText('Holiday folder photo.jpg', { exact: true })).toBeVisible();
  await openSettings(page);
  await expect(page.getByRole('dialog')).toBeVisible();
  expect(requests.some(path => path.startsWith('/assets/') && path.endsWith('.js'))).toBe(true);
  expect(requests.filter(path => ['/src/', '/@vite/', '/@react-refresh'].some(prefix => path.startsWith(prefix)))).toEqual([]);
});

test('production keeps development gallery and accessibility routes out of sign-in', async ({ page, request }) => {
  await desktopFixture(page, { signedOut: true });
  for (const query of ['design-gallery', 'a11y-fixture=auth', 'a11y-fixture=runtime-copy']) {
    await page.goto('/?' + query);
    await expect(page.getByRole('heading', { name: 'QR-first secure sign in', exact: true })).toBeVisible();
    await expect(page.getByLabel('API ID', { exact: true })).toBeVisible();
    await expect(page.locator('[data-a11y-fixture], [data-runtime-language]')).toHaveCount(0);
  }
  for (const path of ['/src/main.tsx', '/@react-refresh', '/@vite/client']) {
    expect((await request.get(path)).status(), path).toBe(404);
  }
});
