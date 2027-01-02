import { expect, test } from '@playwright/test';
import { desktopFixture, nativeCalls } from './desktop-fixture';

test('login defaults to the system proxy before requesting a Telegram QR code', async ({ page }) => {
  await desktopFixture(page, { signedOut: true });
  await page.goto('/');
  await page.getByRole('button', { name: 'Connection settings', exact: true }).click();
  await expect(page.getByLabel('Connection mode', { exact: true })).toHaveValue('system');
  await page.getByRole('button', { name: 'Close', exact: true }).click();
  await page.getByLabel('API ID', { exact: true }).fill('12345');
  await page.getByLabel('API Hash', { exact: true }).fill('synthetic-login-proxy-hash');
  await page.getByRole('button', { name: 'Continue to QR sign in', exact: true }).click();
  await expect.poll(async () => (await nativeCalls(page, 'cmd_auth_qr_login')).length).toBe(1);
  const calls = await page.evaluate(() => (window as any).__desktopTest.calls);
  const apply = calls.findIndex((call: any) => call.command === 'cmd_apply_proxy_settings');
  expect(apply).toBeGreaterThanOrEqual(0);
  expect(calls[apply].args.req).toMatchObject({ enabled: true, proxy_type: 'system' });
  expect(apply).toBeLessThan(calls.findIndex((call: any) => call.command === 'cmd_auth_qr_login'));
});

test('manual proxy can be saved before sign-in and retained across restart without storing its password in JSON', async ({ page }) => {
  await desktopFixture(page, { signedOut: true });
  await page.goto('/');
  await page.getByRole('button', { name: 'Connection settings', exact: true }).click();
  await page.getByLabel('Connection mode', { exact: true }).selectOption('manual');
  await page.getByLabel('Proxy Type', { exact: true }).selectOption('http');
  await page.getByLabel('Host', { exact: true }).fill('127.0.0.1');
  await page.getByLabel('Port', { exact: true }).fill('7890');
  await page.getByLabel('Username', { exact: true }).fill('fixture-user');
  await page.getByLabel('Password', { exact: true }).fill('synthetic-proxy-secret');
  await page.getByRole('button', { name: 'Save connection settings', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Connection settings' })).toHaveCount(0);
  expect((await nativeCalls(page, 'cmd_apply_proxy_settings')).at(-1)?.args.req).toMatchObject({ enabled: true, proxy_type: 'http', host: '127.0.0.1', port: 7890, password: 'synthetic-proxy-secret' });
  await page.reload();
  await page.getByRole('button', { name: 'Connection settings', exact: true }).click();
  await expect(page.getByLabel('Connection mode', { exact: true })).toHaveValue('manual');
  await expect(page.getByLabel('Host', { exact: true })).toHaveValue('127.0.0.1');
  await expect(page.getByLabel('Port', { exact: true })).toHaveValue('7890');
  await expect(page.getByLabel('Password', { exact: true })).toHaveValue('');
  const stored = await page.evaluate(() => localStorage.getItem('desktop-e2e-stores'));
  expect(stored).not.toContain('synthetic-proxy-secret');
  await page.getByLabel('Connection mode', { exact: true }).selectOption('direct');
  await page.getByRole('button', { name: 'Save connection settings', exact: true }).click();
  expect((await nativeCalls(page, 'cmd_apply_proxy_settings')).at(-1)?.args.req.enabled).toBe(false);
});
