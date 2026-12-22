import { createServer } from 'node:net';
import {
  expect, fillRecorder, lab, livePlays, openPorts, playsH264, previewPicture, signedIn, startWith, test, testRecorder, wizard,
} from './lab';

const failure = (dialog: import('@playwright/test').Locator) => dialog.locator('form#connect-form > [role=alert]');
const testButton = (dialog: import('@playwright/test').Locator) => dialog.getByRole('button', { name: /^(Test connection|Retry)$/ });

async function closedPort() {
  const server = createServer();
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as { port: number };
  await new Promise(resolve => server.close(resolve));
  return port;
}

test('device discovery with an empty result and the address fallback', async ({ page, gateway }, testInfo) => {
  testInfo.annotations.push({ type: 'limit', description: 'Discovery answers come from the test, not from a multicast search on the network.' });
  const answers = [[], [{ address: lab.recorder.host, model: 'DS-7608NI-K2', vendor: 'hikvision', serial: null }]];
  const searches: (string | null)[] = [];
  await page.route('**/api/devices/discover', route => {
    searches.push(route.request().postData());
    return route.fulfill({ json: answers[Math.min(searches.length - 1, answers.length - 1)] });
  });
  await signedIn(page);
  const dialog = await startWith(page, 'Discover local devices');
  await expect(dialog.getByText('No devices answered.')).toBeVisible();
  await dialog.getByRole('button', { name: 'Enter an address' }).click();
  await expect(dialog.getByLabel('IP address or hostname')).toBeVisible();
  await dialog.getByRole('button', { name: 'Back' }).click();

  const found = dialog.locator('.found-row', { hasText: lab.recorder.host });
  await expect(found).toContainText('Hikvision · DS-7608NI-K2');
  await found.getByRole('checkbox').check();
  await dialog.getByRole('button', { name: 'Continue (1)' }).click();
  await expect(dialog.getByText(`Address ${lab.recorder.host} · DS-7608NI-K2`)).toBeVisible();
  await fillRecorder(dialog, gateway);
  await testButton(dialog).click();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
  expect(searches.length).toBe(2);
  expect(searches.every(body => !body), 'searching sends no password').toBe(true);
});

test('connection failure and recovery: closed port', async ({ page, gateway }) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Manual connection');
  await fillRecorder(dialog, gateway, { name: 'Lab NVR', address: lab.recorder.host, http: await closedPort() });
  await testButton(dialog).click();
  await expect(failure(dialog)).toContainText('Check that the device is on and on the gateway’s network.');
  expect(await gateway.signIns(), 'no password reached the recorder').toBe(0);
  await dialog.getByLabel('Web port').fill(String(gateway.recorderPort));
  await expect(dialog.getByLabel('Device password'), 'a changed address asks for the password again').toHaveValue('');
  await dialog.getByLabel('Device password').fill(lab.recorder.password);
  await testButton(dialog).click();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
});

test('connection failure and recovery: wrong password sent once', async ({ page, gateway }) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Manual connection');
  await fillRecorder(dialog, gateway, { name: 'Lab NVR', address: lab.recorder.host, password: 'Wrong-device-pass9' });
  const before = await gateway.signIns();
  await testButton(dialog).click();
  await expect(failure(dialog)).toContainText('Check the password before trying again');
  await expect(dialog.getByLabel('Device password')).toHaveValue('');
  const rejected = await gateway.signIns();
  expect(rejected - before, 'one sign-in attempt with the wrong password').toBe(1);
  await page.waitForTimeout(3_000);
  expect(await gateway.signIns(), 'nothing retried on its own').toBe(rejected);
  await dialog.getByLabel('Device password').fill(lab.recorder.password);
  await testButton(dialog).click();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
});

test('connection failure and recovery: simulator stopped then back', async ({ page, gateway }) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Manual connection');
  await fillRecorder(dialog, gateway, { name: 'Lab NVR', address: lab.recorder.host });
  await gateway.recorder('stop');
  await testButton(dialog).click();
  await expect(failure(dialog)).toContainText('Check that the device is on and on the gateway’s network.');
  await gateway.recorder('start');
  await expect(dialog.getByLabel('Device password'), 'an unreachable device keeps the typed password').toHaveValue(lab.recorder.password);
  await testButton(dialog).click();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
});

test('live view preview then the saved camera playing', { tag: '@h264' }, async ({ page, gateway }, testInfo) => {
  await signedIn(page);
  const dialog = await testRecorder(page, gateway);
  const picture = await previewPicture(dialog, 0);
  expect(picture.width).toBeGreaterThan(0);
  expect(picture.height).toBeGreaterThan(0);
  await dialog.getByRole('button', { name: 'Save device' }).click();
  await expect(dialog.getByRole('heading', { name: 'Saved' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Open live view' }).click();
  await expect(dialog).toBeHidden();

  if (testInfo.project.name === 'edge-h264') expect(await playsH264(page), 'installed Edge decodes H.264').toBe(true);
  testInfo.annotations.push({ type: 'transport', description: await livePlays(page) });
});

test('reload in the middle keeps the draft without secrets', async ({ page, gateway, guard }) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Manual connection');
  await fillRecorder(dialog, gateway, { name: 'Lab NVR', address: lab.recorder.host });
  await guard.snapshot(page);
  await page.reload();

  const resumed = wizard(page);
  await expect(resumed.getByText('Picked up where you left off. Enter the password again')).toBeVisible();
  await expect(resumed.getByLabel('Name', { exact: true })).toHaveValue('Lab NVR');
  await expect(resumed.getByLabel('IP address or hostname')).toHaveValue(lab.recorder.host);
  await openPorts(resumed);
  await expect(resumed.getByLabel('Web port')).toHaveValue(String(gateway.recorderPort));
  await expect(resumed.getByLabel('RTSP port')).toHaveValue(String(lab.recorder.rtsp_port));
  await expect(resumed.getByLabel('Device password')).toHaveValue('');
  expect(await page.evaluate(() => sessionStorage.getItem('uvms-connect-draft')), 'a draft is kept in the tab').toBeTruthy();
  await guard.snapshot(page);

  await resumed.getByLabel('Device username').fill(lab.recorder.username);
  await resumed.getByLabel('Device password').fill(lab.recorder.password);
  await testButton(resumed).click();
  await expect(resumed.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
});

test('offline and back online', async ({ page, context, gateway }) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Manual connection');
  await fillRecorder(dialog, gateway, { name: 'Lab NVR', address: lab.recorder.host });
  await context.setOffline(true);
  await testButton(dialog).click();
  await expect(failure(dialog)).toContainText('Couldn’t reach the gateway. Check your connection, then retry.');
  expect(await gateway.signIns(), 'nothing reached the recorder while offline').toBe(0);
  await context.setOffline(false);
  await expect(dialog.getByLabel('Device password')).toHaveValue(lab.recorder.password);
  await testButton(dialog).click();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
});
