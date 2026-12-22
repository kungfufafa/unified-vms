import {
  chooseBrand, expect, lab, mobile, previewPicture, providerNames, sidewaysOverflow, signedIn, startWith, test, testRecorder, wizard,
} from './lab';

test('no horizontal overflow at the mobile size', async ({ page, gateway }, testInfo) => {
  test.skip(!mobile(testInfo.project.name), 'Applies to the phone emulation projects.');
  await page.route('**/api/devices/discover', route => route.fulfill({ json: [] }));
  const screens: Record<string, string[]> = {};
  const check = async (screen: string) => { screens[screen] = await sidewaysOverflow(page); };
  const close = () => wizard(page).getByRole('button', { name: 'Close Add connection' }).click();

  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Set up your control room' })).toBeVisible();
  await check('first owner setup');
  await signedIn(page);
  await check('empty catalog');

  const dialog = await startWith(page, 'Manual connection');
  await check('manual connection form');
  await dialog.getByRole('button', { name: 'Back' }).click();
  await expect(dialog.getByRole('heading', { name: 'How do you want to add it?' })).toBeVisible();
  await check('method list');
  await close();

  await startWith(page, 'Discover local devices');
  await expect(wizard(page).getByText('No devices answered.')).toBeVisible();
  await check('empty discovery');
  await close();

  await startWith(page, 'Scan a QR code');
  await check('label brands');
  await chooseBrand(wizard(page), 'Hikvision');
  await check('label scanner');
  await close();

  const accounts = await startWith(page, 'Connect an existing account');
  const panel = accounts.getByRole('region', { name: 'Vendor accounts' });
  await expect(panel.locator('form.account-sign-in')).toBeVisible();
  await check('account sign-in');
  const imou = lab.accounts.find(account => account.provider === 'imou_life')!;
  await panel.getByRole('group', { name: 'Vendor' }).getByRole('button', { name: providerNames.imou_life, exact: true }).click();
  await panel.getByLabel('Imou Life email, phone number or username').fill(imou.username);
  await panel.getByLabel('Imou Life password', { exact: true }).fill(imou.password);
  await panel.getByRole('button', { name: 'Sign in', exact: true }).click();
  await expect(panel.locator('.camera-choice')).toHaveCount(imou.cameras);
  await check('account camera list');
  await close();

  const review = await testRecorder(page, gateway);
  await previewPicture(review, 0);
  await check('review with preview');
  await review.getByRole('button', { name: 'Save device' }).click();
  await review.getByRole('button', { name: 'Open live view' }).click();
  await expect(page.locator('.focus-video .video-status')).toHaveText('Playing', { timeout: 30_000 });
  await check('live view');

  expect(Object.fromEntries(Object.entries(screens).filter(([, found]) => found.length))).toEqual({});
});
