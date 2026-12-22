import { expect, owner, siteName, test, wizard } from './lab';

test('the app connects by itself once the gateway answers', async ({ page }) => {
  let asked = 0;
  await page.route('**/api/health', route => {
    asked += 1;
    if (asked === 1) return route.abort('connectionrefused');
    // The second request gets no answer at all.
    if (asked > 2) return route.continue();
  });
  await page.goto('/');
  await expect(page.getByRole('alert')).toHaveText('The gateway doesn’t answer. Trying again…');
  await expect(page.getByRole('heading', { name: 'Connecting to gateway' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Set up your control room' })).toBeVisible({ timeout: 45_000 });
  await expect(page.getByRole('alert')).toHaveCount(0);
  expect(asked).toBe(3);
});

test('first admin and site', async ({ page }) => {
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Set up your control room' })).toBeVisible();
  await page.getByLabel('Username').fill(owner.username);
  await page.getByLabel('Display name').fill(owner.display);
  await page.getByLabel('Password', { exact: true }).fill(owner.password);
  await page.getByLabel('Repeat password', { exact: true }).fill(owner.password);
  await page.getByRole('button', { name: 'Create system owner' }).click();

  await expect(page.getByRole('heading', { name: 'Connect your first recorder or camera' })).toBeVisible();
  await page.getByRole('button', { name: /^Manual connection/ }).click();
  const site = page.getByRole('dialog', { name: 'Add site' });
  await expect(site.getByText('Create a site before adding a device.')).toBeVisible();
  await site.getByLabel('Name').fill(siteName);
  await site.getByRole('button', { name: 'Save site' }).click();

  const dialog = wizard(page);
  await expect(dialog.getByRole('heading', { name: 'Sign in and test' })).toBeVisible();
  await expect(dialog.getByLabel('Site').locator('option:checked')).toHaveText(siteName);
  const sites = await (await page.request.get('/api/sites')).json();
  expect(sites.map((item: { name: string }) => item.name)).toEqual([siteName]);
  const health = await (await page.request.get('/api/health')).json();
  expect(health).toMatchObject({ authenticated: true, needs_bootstrap: false, user: { username: owner.username, role: 'system_owner' } });
});
