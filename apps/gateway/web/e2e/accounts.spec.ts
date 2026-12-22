import type { Locator, Page } from '@playwright/test';
import { expect, lab, providerNames, signedIn, startWith, test, type Account, type Provider } from './lab';

// What the synthetic providers in crates/vms-application/src/vendor_accounts/sim.rs do.
const expected: Record<Provider, { code: boolean; importable: number }> = {
  hik_connect: { code: true, importable: 3 },
  dmss: { code: false, importable: 2 },
  ezviz: { code: true, importable: 1 },
  imou_life: { code: false, importable: 1 },
};
const cameras = (count: number) => `${count} camera${count === 1 ? '' : 's'}`;

async function accountPanel(page: Page) {
  const dialog = await startWith(page, 'Connect an existing account');
  const panel = dialog.getByRole('region', { name: 'Vendor accounts' });
  await expect(panel.locator('form.account-sign-in')).toBeVisible();
  return panel;
}

async function signIn(panel: Locator, account: Account, password = account.password) {
  const name = providerNames[account.provider];
  const vendors = panel.getByRole('group', { name: 'Vendor' });
  if (await vendors.count()) await vendors.getByRole('button', { name, exact: true }).click();
  await expect(panel.getByRole('heading', { name: `Connect your ${name} account` })).toBeVisible();
  if (account.regions.length > 1) await panel.getByLabel('Account region').selectOption(account.region);
  await panel.getByLabel(`${name} email, phone number or username`).fill(account.username);
  await panel.getByLabel(`${name} password`, { exact: true }).fill(password);
  await panel.getByRole('button', { name: 'Sign in', exact: true }).click();
}

async function enterCode(panel: Locator, code: string) {
  await expect(panel.getByRole('heading', { name: 'Enter the verification code' })).toBeVisible();
  await panel.getByLabel('Verification code').fill(code);
  await panel.getByRole('button', { name: 'Verify' }).click();
}

async function link(panel: Locator, account: Account) {
  await signIn(panel, account);
  if (expected[account.provider].code) await enterCode(panel, lab.code);
  await expect(panel.locator('.account-detail h3')).toHaveText(new RegExp(`^${providerNames[account.provider]} · `));
  await expect(panel.locator('.account-detail')).toContainText(`${cameras(account.cameras)} listed`);
}

const idle = (panel: Locator) => expect(panel).toHaveAttribute('aria-busy', 'false');
const channelCount = async (page: Page) => (await (await page.request.get('/api/channels')).json()).length as number;

for (const provider of Object.keys(expected) as Provider[]) {
  test(`account lifecycle: ${providerNames[provider]}`, async ({ page }) => {
    const account = lab.accounts.find(item => item.provider === provider)!;
    const { code, importable } = expected[provider];
    await signedIn(page);
    const panel = await accountPanel(page);

    await signIn(panel, account, 'Wrong-password-7');
    await expect(panel.locator('.account-feedback [role=alert]')).toBeVisible();
    await expect(panel.getByLabel(`${providerNames[provider]} password`, { exact: true })).toHaveValue('');
    if (code) {
      await signIn(panel, account);
      await enterCode(panel, '000000');
      await expect(panel.locator('.account-feedback [role=alert]')).toContainText('Sign in again to get a new code.');
    }
    await link(panel, account);

    const choices = panel.locator('.camera-choice');
    await expect(choices).toHaveCount(account.cameras);
    await expect(choices.locator('input:enabled')).toHaveCount(importable);
    if (importable > 1) await panel.getByRole('button', { name: `Select all importable (${importable})` }).click();
    else await choices.locator('input:enabled').check();
    await panel.locator('.account-import-bar').getByRole('button', { name: `Import ${cameras(importable)}` }).click();
    await expect(panel.getByRole('heading', { name: `Import ${cameras(importable)} to ` })).toBeVisible();
    await panel.getByLabel('Save these cameras without a video check').check();
    await panel.locator('form.account-confirm').getByRole('button', { name: `Import ${cameras(importable)}` }).click();
    await expect(panel.getByRole('heading', { name: 'Import summary' })).toBeVisible();
    await expect(panel.locator('.import-summary')).toContainText(`${importable} selected → ${importable} saved`);
    expect(await channelCount(page)).toBe(importable);

    await panel.getByRole('button', { name: 'Sync', exact: true }).click();
    await idle(panel);
    await expect(panel.locator('.account-feedback [role=alert]')).toHaveCount(0);
    await expect(panel.locator('.account-list')).toContainText('Synced just now');
    await expect(choices.filter({ hasText: 'Already added' })).toHaveCount(importable);

    await panel.getByRole('button', { name: 'Unlink', exact: true }).click();
    await panel.getByRole('button', { name: 'Unlink account' }).click();
    await expect(panel.getByText('No account is linked yet.')).toBeVisible();
    expect(await channelCount(page), 'imported cameras stay after unlinking').toBe(importable);
  });
}

test('two accounts of the same provider and switching between them', async ({ page }) => {
  const [owner, friend] = lab.accounts.filter(account => account.provider === 'hik_connect');
  await signedIn(page);
  const panel = await accountPanel(page);
  await link(panel, owner);
  await panel.getByRole('button', { name: 'Add another account' }).click();
  await link(panel, friend);

  const accounts = panel.locator('.account-list li button');
  await expect(accounts).toHaveCount(2);
  const ownerButton = accounts.filter({ hasText: owner.username.split('@')[1] });
  const friendButton = accounts.filter({ hasText: friend.username.split('@')[1] });
  await expect(friendButton).toHaveAttribute('aria-pressed', 'true');
  await expect(panel.locator('.camera-choice')).toHaveCount(friend.cameras);
  await panel.locator('.camera-choice input:enabled').first().check();
  await expect(panel.locator('.account-import-bar')).toContainText('1 selected');

  await ownerButton.click();
  await idle(panel);
  await expect(ownerButton).toHaveAttribute('aria-pressed', 'true');
  await expect(friendButton).toHaveAttribute('aria-pressed', 'false');
  await expect(panel.locator('.camera-choice')).toHaveCount(owner.cameras);
  await expect(panel.locator('.camera-choice', { hasText: 'Teras' })).toHaveCount(1);
  await expect(panel.locator('.account-import-bar')).toContainText('0 selected');

  await friendButton.click();
  await idle(panel);
  await expect(panel.locator('.camera-choice')).toHaveCount(friend.cameras);
  await expect(panel.locator('.camera-choice', { hasText: 'Teras' })).toHaveCount(0);
  await expect(panel.locator('.account-import-bar')).toContainText('0 selected');
});
