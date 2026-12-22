import type { Locator, Page } from '@playwright/test';
import { expect, lab, livePlays, providerNames, signedIn, startWith, trialTest as test, wizard } from './lab';

const synthetic = 'The vendor and its video relay are simulators. No real account or camera is involved.';

type Account = (typeof lab.trial.accounts)[number];

/** Turns the trial on and signs in, answering the picture and the emailed code. */
async function link(page: Page, account: Account) {
  const name = providerNames[account.provider];
  const dialog = await startWith(page, 'Connect an existing account');
  const panel = dialog.getByRole('region', { name: 'Vendor accounts' });
  await expect(panel.getByRole('heading', { name: 'Experimental sign-in' })).toBeVisible();
  await panel.getByRole('button', { name: `Try ${name} sign-in` }).click();
  await panel.getByRole('button', { name: 'Connect an account' }).click();
  await expect(panel.getByRole('heading', { name: `Connect your ${name} account` })).toBeVisible();
  await signIn(panel, account);
  await answerChecks(panel);
  return panel;
}

/** Fills and sends the open sign-in form. */
async function signIn(panel: Locator, account: Account) {
  const name = providerNames[account.provider];
  await expect(panel.getByText('This sign-in is experimental')).toBeVisible();
  await panel.getByLabel(`${name} email, phone number or username`).fill(account.username);
  await panel.getByLabel(`${name} password`, { exact: true }).fill(account.password);
  await panel.getByRole('button', { name: 'Sign in', exact: true }).click();
}

/** Answers the checks a vendor makes for a computer it doesn't know. */
async function answerChecks(panel: Locator) {
  await expect(panel.getByRole('heading', { name: 'Enter the characters in the picture' })).toBeVisible();
  const picture = panel.getByRole('img', { name: 'Characters to read' });
  await expect.poll(() => picture.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);
  await panel.getByLabel('Characters', { exact: true }).fill(lab.trial.image_text);
  await panel.getByRole('button', { name: 'Verify' }).click();

  await expect(panel.getByRole('heading', { name: 'Enter the verification code' })).toBeVisible();
  await panel.getByLabel('Verification code').fill(lab.trial.code);
  await panel.getByRole('button', { name: 'Verify' }).click();
  await expect(panel.locator('.account-detail')).toContainText('5 cameras listed');
}

async function importAll(panel: Locator) {
  await panel.getByRole('button', { name: 'Select all importable (5)' }).click();
  await panel.locator('.account-import-bar').getByRole('button', { name: 'Import 5 cameras' }).click();
  await panel.getByLabel('Save these cameras without a video check').check();
  await panel.locator('form.account-confirm').getByRole('button', { name: 'Import 5 cameras' }).click();
  await expect(panel.locator('.import-summary')).toContainText('5 selected → 5 saved');
}

async function openCamera(page: Page, name: string) {
  await page.getByRole('button', { name: 'Live wall', exact: true }).click();
  const show = page.getByRole('button', { name: 'Show camera drawer' });
  if (await show.isVisible()) await show.click();
  await page.locator('#sidebar .source-device').getByRole('button', { name, exact: true }).click();
}

for (const account of lab.trial.accounts) {
  const name = providerNames[account.provider];
  test(`experimental ${name} account from sign-in to live video`, { tag: '@h264' }, async ({ page, trial }, testInfo) => {
    testInfo.annotations.push({ type: 'limit', description: synthetic });
    await signedIn(page);
    expect((await trial.vendor()).requests, 'nothing reaches the vendor while the trial is off').toBe(0);
    await importAll(await link(page, account));
    await wizard(page).getByRole('button', { name: 'Close Add connection' }).click();

    // Encrypted video names the code it needs instead of showing an empty picture.
    await openCamera(page, 'Gudang 2');
    await expect(page.locator('.focus-video')).toContainText('The camera encrypts its video. Enter its verification code.', { timeout: 30_000 });
    const asked = (await trial.vendor()).requests;
    await page.waitForTimeout(4_000);
    expect((await trial.vendor()).requests - asked, 'the player retries every 2 seconds, the gateway asks the vendor less often').toBeLessThan(3);

    await page.getByRole('button', { name: 'Fleet & Devices', exact: true }).click();
    const recorder = page.locator('.items li', { hasText: 'Gudang NVR' });
    await recorder.getByRole('button', { name: 'Edit' }).click();
    const edit = page.getByRole('dialog', { name: 'Edit device' });
    await expect(edit.getByRole('textbox', { name: 'Serial number' })).not.toBeEditable();
    await edit.getByLabel('Verification code (only for encrypted video)').fill(lab.trial.label_code);
    await edit.getByRole('button', { name: 'Save device' }).click();
    await expect(edit).toBeHidden();

    await openCamera(page, 'Gudang 2');
    testInfo.annotations.push({ type: 'transport', description: await livePlays(page) });
    const seen = await trial.vendor();
    expect(seen.streams).toBeGreaterThan(0);
    expect(seen.saw_label_code, 'the label code never leaves the gateway').toBe(false);
  });
}

test('a session the vendor ended asks for a new sign-in, and turning the trial off leaves only the sign-out', async ({ page, trial }, testInfo) => {
  testInfo.annotations.push({ type: 'limit', description: synthetic });
  const account = lab.trial.accounts[0];
  const name = providerNames[account.provider];
  await signedIn(page);
  const panel = await link(page, account);
  await trial.endSessions();
  await panel.getByRole('button', { name: 'Sync', exact: true }).click();
  await expect(panel.locator('.account-list')).toContainText('Needs sign-in');
  await expect(panel.locator('.camera-choice'), 'the last camera list stays').toHaveCount(5);
  await panel.getByRole('button', { name: 'Sign in again' }).click();
  await signIn(panel, account);
  // The vendor knows this computer now, so it asks for no picture and no code.
  await expect(panel.locator('.account-list')).toContainText('Signed in');
  expect((await trial.vendor()).sessions).toBeGreaterThan(0);

  await panel.getByRole('button', { name: `Turn off the ${name} trial` }).click();
  await expect(panel.getByRole('button', { name: `Try ${name} sign-in` })).toBeVisible();
  await panel.locator('.account-list li button').click();
  await expect(panel.getByText(`Linking ${name} accounts is turned off on this gateway.`)).toBeVisible();
  const before = await trial.vendor();
  await expect(panel.getByRole('button', { name: 'Sync', exact: true })).toHaveCount(0);
  await panel.getByRole('button', { name: 'Unlink', exact: true }).click();
  await panel.getByRole('button', { name: 'Unlink account' }).click();
  await expect(panel.getByText('No account is linked yet.')).toBeVisible();
  const after = await trial.vendor();
  expect(after.sessions, 'unlinking signs out at the vendor').toBe(before.sessions - 1);
  expect(after.requests - before.requests, 'the sign-out is the only request').toBe(1);
});
