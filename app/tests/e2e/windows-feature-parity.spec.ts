import { expect, test } from '@playwright/test';
import { desktopFixture, nativeCalls, openSettings } from './desktop-fixture';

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
  test('Windows automatically checks, waits for consent and installs the offered revision from About', async ({ page }) => {
    const version = '4.6.0-r100';
    await desktopFixture(page, { platform: 'windows', windowsUpdate: { version } });
    await page.goto('/');
    const prompt = page.getByRole('status').filter({ hasText: version });
    await expect(prompt).toBeVisible();
    expect(await nativeCalls(page, 'cmd_check_windows_update')).toHaveLength(1);
    expect(await nativeCalls(page, 'cmd_install_windows_update')).toHaveLength(0);
    await prompt.getByRole('button', { name: 'Close' }).click();
    await openSettings(page);
    const settings = page.getByRole('dialog', { name: 'Settings', exact: true });
    await settings.getByRole('button', { name: 'About', exact: true }).click();
    await settings.getByRole('button', { name: 'Check for Updates' }).click();
    await settings.getByRole('button', { name: 'Update & Restart' }).click();
    await expect.poll(() => nativeCalls(page, 'cmd_install_windows_update')).toEqual([
      { command: 'cmd_install_windows_update', args: { version } },
    ]);
  });

  test('Windows checks silently at sign-in and allows retry after a failed update', async ({ page }) => {
    await desktopFixture(page, { platform: 'windows', signedOut: true, windowsUpdate: { version: '4.7.0-r1', failInstall: true } });
    await page.goto('/');
    const update = page.getByRole('button', { name: 'Update & Restart' });
    await update.click();
    await expect(page.getByText(/Update failed:/).first()).toBeVisible();
    await expect(update).toBeEnabled();
    await expect(page.getByLabel('API ID', { exact: true })).toBeVisible();
  });

  test('Windows manual check reports an offline GitHub and keeps the releases link available', async ({ page }) => {
    await desktopFixture(page, { platform: 'windows', windowsUpdate: { version: null, failCheck: true } });
    await page.goto('/');
    await openSettings(page);
    const settings = page.getByRole('dialog', { name: 'Settings', exact: true });
    await settings.getByRole('button', { name: 'About', exact: true }).click();
    await settings.getByRole('button', { name: 'Check for Updates' }).click();
    await expect(settings.getByText(/Update check failed:/)).toBeVisible();
    await expect(settings.getByRole('button', { name: 'GitHub' })).toBeEnabled();
  });

  test('Windows About identifies the branded build and revision', async ({ page }) => {
    await desktopFixture(page, { platform: 'windows' });
    await page.goto('/');
    await openSettings(page);
    const settings = page.getByRole('dialog', { name: 'Settings', exact: true });
    await settings.getByRole('button', { name: 'About', exact: true }).click();
    await expect(settings.getByRole('heading', { name: 'Drive for Telegram - Wanqiua' })).toBeVisible();
    await settings.getByRole('button', { name: 'Check for Updates' }).click();
    await expect(settings.getByText("You're on the latest version")).toBeVisible();
    await expect(settings.getByText(/v\d+\.\d+\.\d+-r\d+ · [0-9a-f]{7,40}/)).toBeVisible();
  });
}
