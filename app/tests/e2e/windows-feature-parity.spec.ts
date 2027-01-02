import { expect, test } from '@playwright/test';
import { desktopFixture, openSettings } from './desktop-fixture';

// Follow the same Windows entry points in regular and branded production builds.
test('Windows sign-in offers connection settings before Telegram authentication', async ({ page }) => {
  await desktopFixture(page, { platform: 'windows', signedOut: true });
  await page.goto('/');
  await expect(page.getByLabel('API ID', { exact: true })).toBeVisible();
  const connection = page.getByRole('button', { name: 'Connection settings', exact: true });
  await expect(connection).toBeVisible();
  await connection.click();
  await expect(page.getByLabel('Connection mode', { exact: true })).toHaveValue('system');
});

test('Windows video menu retains the local player and direct tag editor', async ({ page }) => {
  await desktopFixture(page, { platform: 'windows', video: true });
  await page.goto('/');
  await page.getByRole('group', { name: 'Holiday folder video.mp4', exact: true }).click({ button: 'right' });
  await expect(page.getByRole('button', { name: 'Use local player', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Edit tags', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Edit tags' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Common tags' })).toBeVisible();
});

if (process.env.VITE_WINDOWS_FORK === '1') {
  test('Windows About identifies the branded build and revision', async ({ page }) => {
    await desktopFixture(page, { platform: 'windows' });
    await page.goto('/');
    await openSettings(page);
    const settings = page.getByRole('dialog', { name: 'Settings', exact: true });
    await settings.getByRole('button', { name: 'About', exact: true }).click();
    await expect(settings.getByRole('heading', { name: 'Drive for Telegram - Wanqiua' })).toBeVisible();
    await expect(settings.getByText(/v\d+\.\d+\.\d+-r\d+ · [0-9a-f]{7,40}/)).toBeVisible();
  });
}
