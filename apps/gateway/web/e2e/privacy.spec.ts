import type { Page } from '@playwright/test';
import { chooseBrand, expect, lab, owner, previewPicture, siteName, startWith, test, testRecorder, wizard } from './lab';
import { synthetic } from './labels';

async function typed(page: Page, name: string, value: string) {
  await page.getByLabel(name, { exact: true }).fill(value);
}

test('no password, code or full serial in storage, URL or console', async ({ page, gateway, guard }) => {
  guard.secret(synthetic.ezviz.serial, 'full serial');
  await page.goto('/');
  await typed(page, 'Username', owner.username);
  await typed(page, 'Display name', owner.display);
  await typed(page, 'Password', owner.password);
  await typed(page, 'Repeat password', owner.password);
  await page.getByRole('button', { name: 'Create system owner' }).click();
  await expect(page.getByRole('heading', { name: 'Connect your first recorder or camera' })).toBeVisible();
  await page.request.post('/api/sites', { data: { name: siteName, timezone: 'Asia/Jakarta', latitude: null, longitude: null } });
  await page.reload();
  await guard.snapshot(page);

  const accounts = await startWith(page, 'Connect an existing account');
  const panel = accounts.getByRole('region', { name: 'Vendor accounts' });
  const hik = lab.accounts.find(account => account.provider === 'hik_connect')!;
  await panel.getByLabel('Account region').selectOption(hik.region);
  await panel.getByLabel('Hik-Connect email, phone number or username').fill(hik.username);
  await panel.getByLabel('Hik-Connect password', { exact: true }).fill(hik.password);
  await panel.getByRole('button', { name: 'Sign in', exact: true }).click();
  await panel.getByLabel('Verification code').fill(lab.code);
  await panel.getByRole('button', { name: 'Verify' }).click();
  await expect(panel.locator('.camera-choice')).toHaveCount(hik.cameras);
  await guard.snapshot(page);
  await accounts.getByRole('button', { name: 'Close Add connection' }).click();

  const serial = await startWith(page, 'Connect by serial number');
  await chooseBrand(serial, 'EZVIZ');
  await serial.getByLabel('Serial number (SN)').fill(synthetic.ezviz.serial);
  await serial.getByRole('button', { name: 'Use this serial number' }).click();
  await expect(serial.getByRole('heading', { name: 'Device label read' })).toBeVisible();
  await guard.snapshot(page);
  await page.reload();
  await guard.snapshot(page);
  await wizard(page).getByRole('button', { name: 'Close Add connection' }).click();

  const review = await testRecorder(page, gateway);
  await previewPicture(review, 1);
  await guard.snapshot(page);
  await page.reload();
  await guard.snapshot(page);
});
