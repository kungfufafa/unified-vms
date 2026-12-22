import { chooseBrand, expect, fillRecorder, lab, signedIn, startWith, test } from './lab';
import { dahuaLabel, hikvisionLabel, imouLabel, labelPhoto, plainLabel, synthetic } from './labels';

const masked = (serial: string) => new RegExp(`^•+${serial.slice(-4)}$`);
const scanner = (dialog: import('@playwright/test').Locator) => dialog.getByRole('region', { name: 'Read the device label' });

test.beforeEach(({ guard }) => {
  for (const { serial } of Object.values(synthetic)) guard.secret(serial, 'full serial');
  guard.secret(synthetic.hikvision.verification, 'label verification code');
  guard.secret(synthetic.ezviz.verification, 'label verification code');
  guard.secret(synthetic.imou.safety, 'label safety code');
});

test('QR photo upload with a generated label image', async ({ page, browser, gateway }) => {
  await signedIn(page);
  let dialog = await startWith(page, 'Scan a QR code');
  await chooseBrand(dialog, 'Hikvision');
  await dialog.locator('input[type=file]').setInputFiles({ name: 'label.png', mimeType: 'image/png', buffer: await labelPhoto(browser, [hikvisionLabel]) });
  await expect(dialog.getByRole('heading', { name: 'Device label read' })).toBeVisible();
  await expect(dialog.locator('dl.facts code')).toHaveText(masked(synthetic.hikvision.serial));
  await expect(dialog).not.toContainText(synthetic.hikvision.serial);
  await dialog.getByRole('button', { name: /^Enter its IP address/ }).click();
  await expect(dialog.getByLabel('Brand')).toHaveValue('hikvision');
  await fillRecorder(dialog, gateway, { name: 'Label NVR', address: lab.recorder.host });
  await dialog.getByRole('button', { name: 'Test connection' }).click();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
  await dialog.getByRole('button', { name: 'Close Add connection' }).click();

  dialog = await startWith(page, 'Scan a QR code');
  await chooseBrand(dialog, 'Imou');
  await dialog.locator('input[type=file]').setInputFiles({ name: 'imou.png', mimeType: 'image/png', buffer: await labelPhoto(browser, [imouLabel]) });
  await expect(dialog.locator('dl.facts')).toContainText('Read from the label (hidden)');
  await expect(dialog).not.toContainText(synthetic.imou.safety);
  await dialog.getByRole('button', { name: /^Enter its address \(ONVIF or RTSP\)/ }).click();
  await expect(dialog.getByLabel('Brand')).toHaveValue('onvif');
  await dialog.getByLabel('Use the safety code from the label as the password').check();
  await expect(dialog.getByLabel('Device password')).toHaveValue(synthetic.imou.safety);
});

test('unreadable photo and mixed brand photo', async ({ page, browser }) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Scan a QR code');
  await chooseBrand(dialog, 'Hikvision');
  const photo = dialog.locator('input[type=file]');
  const problem = scanner(dialog).getByRole('alert');

  await photo.setInputFiles({ name: 'label.jpg', mimeType: 'image/jpeg', buffer: Buffer.from('not a picture at all') });
  await expect(problem).toHaveText('Couldn’t read the photo. Try a JPEG, PNG or WebP image.');
  await photo.setInputFiles({ name: 'bracket.png', mimeType: 'image/png', buffer: await labelPhoto(browser, [plainLabel]) });
  await expect(problem).toHaveText('No device serial number found. Choose a clearer photo of the device QR or enter the SN manually.');
  await photo.setInputFiles({ name: 'two-labels.png', mimeType: 'image/png', buffer: await labelPhoto(browser, [hikvisionLabel, dahuaLabel]) });
  await expect(problem).toHaveText('More than one serial number found. Crop the photo to one device label.');
  await expect(dialog.getByRole('heading', { name: 'Scan a QR code' })).toBeVisible();
});

test.describe('with a camera', () => {
  test.use({ cameraSees: [hikvisionLabel] });
  test.skip(({ browserName }) => browserName !== 'chromium', 'Only Chromium can play a film as its camera.');

  test('label scanned with the camera', async ({ page }) => {
    await signedIn(page);
    const dialog = await startWith(page, 'Scan a QR code');
    await chooseBrand(dialog, 'Hikvision');
    await dialog.getByRole('button', { name: 'Scan with camera' }).click();
    await expect(dialog.getByRole('heading', { name: 'Device label read' })).toBeVisible();
    await expect(dialog.locator('dl.facts code')).toHaveText(masked(synthetic.hikvision.serial));
    await expect(dialog).not.toContainText(synthetic.hikvision.serial);
    expect(await page.evaluate(() => document.querySelectorAll('video').length), 'the camera picture is gone').toBe(0);
  });
});

test('camera denied then manual serial number', async ({ page }, testInfo) => {
  await signedIn(page);
  const dialog = await startWith(page, 'Scan a QR code');
  await chooseBrand(dialog, 'Hikvision');
  const cameraApi = await page.evaluate(() => !!navigator.mediaDevices?.getUserMedia);
  await dialog.getByRole('button', { name: 'Scan with camera' }).click();
  if (cameraApi) {
    await expect(scanner(dialog).getByRole('alert')).toHaveText('Camera access is blocked for this site. Choose a photo or type the serial number instead.');
  } else {
    testInfo.annotations.push({ type: 'limit', description: 'This WebKit build has no camera API, so no permission prompt was denied. The page offered the typed fallback.' });
    await expect(scanner(dialog).getByRole('alert')).toContainText('Choose a photo or type the serial number instead.');
  }
  await expect(dialog.getByRole('button', { name: 'Scan with camera' })).toBeVisible();
  await scanner(dialog).getByLabel('Or type the serial number (SN)').fill(synthetic.hikvision.serial);
  await scanner(dialog).getByRole('button', { name: 'Use this serial number' }).click();
  await expect(dialog.getByRole('heading', { name: 'Device label read' })).toBeVisible();
  await expect(dialog.locator('dl.facts code')).toHaveText(masked(synthetic.hikvision.serial));
});

const serialCases = [
  { brand: 'Hikvision', serial: synthetic.hikvision.serial, address: /^Enter its IP address/, form: 'hikvision', reach: 'The Hikvision label identifies the device.' },
  { brand: 'Dahua', serial: synthetic.dahua.serial, address: /^Enter its IP address/, form: 'dahua', reach: 'Connecting by serial number (P2P) isn’t available on this gateway.' },
  { brand: 'EZVIZ', serial: synthetic.ezviz.serial, address: /^Enter its IP address/, form: 'ezviz', reach: 'The EZVIZ label identifies the device.' },
  { brand: 'Imou', serial: synthetic.imou.serial, address: /^Enter its address \(ONVIF or RTSP\)/, form: 'onvif', reach: 'Connecting by serial number (P2P) isn’t available on this gateway.' },
];

for (const item of serialCases) {
  test(`manual serial number: ${item.brand}`, async ({ page, gateway }) => {
    await signedIn(page);
    const dialog = await startWith(page, 'Connect by serial number');
    await expect(dialog.getByText('Choose the brand on the label first.')).toBeVisible();
    await chooseBrand(dialog, item.brand);
    await scanner(dialog).getByLabel('Serial number (SN)').fill(item.serial);
    await scanner(dialog).getByRole('button', { name: 'Use this serial number' }).click();
    await expect(dialog.getByRole('heading', { name: 'Device label read' })).toBeVisible();
    await expect(dialog.locator('dl.facts dd').first()).toHaveText(item.brand);
    await expect(dialog.locator('dl.facts code')).toHaveText(masked(item.serial));
    await expect(dialog).not.toContainText(item.serial);
    await expect(dialog.getByText(item.reach)).toBeVisible();
    await dialog.getByRole('button', { name: item.address }).click();
    await expect(dialog.getByLabel('Brand')).toHaveValue(item.form);
    if (item.form === 'ezviz') {
      await expect(dialog.getByLabel('Verification code')).toBeVisible();
      await expect(dialog.getByLabel('Device username')).toHaveCount(0);
    }
    if (item.form === 'hikvision') {
      await fillRecorder(dialog, gateway, { name: 'Serial NVR', address: lab.recorder.host });
      await dialog.getByRole('button', { name: 'Test connection' }).click();
      await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
    }
  });
}
