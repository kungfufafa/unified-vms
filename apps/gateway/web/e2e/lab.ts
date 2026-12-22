// Fixtures for the Easy Connect browser lab. `npm run e2e` starts the lab and passes its
// JSON line in UVMS_LAB. Every test gets its own gateway with an empty catalog.
import { writeFileSync } from 'node:fs';
import { test as base, chromium, expect, type Locator, type Page } from '@playwright/test';
import { cameraArgs, onPhone } from './android';
import { labelPhoto, type Label } from './labels';

export type Provider = 'hik_connect' | 'dmss' | 'ezviz' | 'imou_life';
export type Account = {
  provider: Provider; username: string; password: string; region: string; regions: string[];
  cameras: number; serials: string[];
};
type LabInfo = {
  gateway: string; control: string; code: string; accounts: Account[];
  /** What the synthetic vendor behind `trialGateway` accepts. */
  trial: {
    accounts: { provider: 'ezviz' | 'hik_connect'; username: string; password: string }[];
    serials: string[]; image_text: string; code: string; label_code: string;
  };
  recorder: { host: string; http_port: number; rtsp_port: number; channels: number; username: string; password: string };
};

function readLab(): LabInfo {
  const text = process.env.UVMS_LAB;
  if (!text) throw new Error('UVMS_LAB is not set. Run `npm run e2e`, which starts the simulator lab first.');
  return JSON.parse(text) as LabInfo;
}

export const lab = readLab();
export const owner = { username: 'owner', display: 'Lab Owner', password: 'Owner-e2e-pass1' };
export const siteName = 'Gudang Utama';
export const providerNames: Record<Provider, string> = { hik_connect: 'Hik-Connect', dmss: 'DMSS', ezviz: 'EZVIZ', imou_life: 'Imou Life' };

async function control<T>(path: string, method = 'POST'): Promise<T> {
  const response = await fetch(lab.control + path, { method });
  if (!response.ok) throw new Error(`Lab control ${method} ${path} answered ${response.status}.`);
  return response.json() as Promise<T>;
}

export type Gateway = {
  url: string;
  /** The web port of this gateway's own two-channel ISAPI recorder. */
  recorderPort: number;
  recorder: (action: 'stop' | 'start') => Promise<void>;
  /** Requests the recorder received with an Authorization header since it last started. */
  signIns: () => Promise<number>;
};

export type TrialGateway = {
  url: string;
  /** What the synthetic vendor and its video relay saw so far. */
  vendor: () => Promise<{ requests: number; sessions: number; streams: number; saw_label_code: boolean }>;
  /** The vendor ends every session, renews none and drops the video. */
  endSessions: () => Promise<void>;
};

export type Guard = {
  /** Fails the test if `value` shows up in web storage, a URL or the console. */
  secret: (value: string, kind: string) => void;
  /** Records the page's web storage now, for a check at the end of the test. */
  snapshot: (page: Page) => Promise<void>;
};

const knownSecrets = () => new Map<string, string>([
  [owner.password, 'operator password'],
  [lab.recorder.password, 'device password'],
  [lab.code, 'one-time code'],
  ...lab.accounts.map(account => [account.password, `${providerNames[account.provider]} password`] as [string, string]),
  ...lab.accounts.flatMap(account => account.serials.map(serial => [serial, 'full serial'] as [string, string])),
  [lab.trial.code, 'one-time code'],
  [lab.trial.image_text, 'image text'],
  [lab.trial.label_code, 'label code'],
  ...lab.trial.accounts.map(account => [account.password, `${providerNames[account.provider]} trial password`] as [string, string]),
  ...lab.trial.serials.map(serial => [serial, 'full serial'] as [string, string]),
]);

export const test = base.extend<{ gateway: Gateway; guard: Guard; cameraSees: Label[] }>({
  cameraSees: [[], { option: true }],
  gateway: async ({}, use) => {
    const created = await control<{ id: string; url: string; recorder_port: number }>('/gateways');
    await use({
      url: created.url,
      recorderPort: created.recorder_port,
      recorder: async action => { await control(`/gateways/${created.id}/recorder/${action}`); },
      signIns: async () => (await control<{ credentialed: number }>(`/gateways/${created.id}/recorder`, 'GET')).credentialed,
    });
    await control(`/gateways/${created.id}`, 'DELETE');
  },
  baseURL: async ({ gateway }, use) => use(gateway.url),
  context: async ({ context, browser, baseURL, cameraSees }, use, testInfo) => {
    const film = cameraSees.length ? testInfo.outputPath('film.mjpeg') : undefined;
    if (film) writeFileSync(film, await labelPhoto(browser, cameraSees, 'jpeg'));
    if (testInfo.project.name === 'android-emulator') return onPhone(baseURL!, use, film);
    if (!film) return use(context);
    const seeing = await chromium.launch({ channel: 'chromium', args: cameraArgs(film) });
    await use(await seeing.newContext({ ...testInfo.project.use, baseURL }));
    await seeing.close();
  },
  guard: [async ({ context }, use) => {
    const secrets = knownSecrets();
    const seen: { where: string; text: string }[] = [];
    const watch = (page: Page) => {
      page.on('console', message => seen.push({ where: 'the console', text: message.text() }));
      page.on('pageerror', error => seen.push({ where: 'the console', text: String(error) }));
      page.on('request', request => seen.push({ where: 'a request URL', text: request.url() }));
      page.on('framenavigated', frame => seen.push({ where: 'the page URL', text: frame.url() }));
    };
    const snapshot = async (page: Page) => {
      const [local, session] = await page.evaluate(() => [JSON.stringify({ ...localStorage }), JSON.stringify({ ...sessionStorage })]);
      seen.push({ where: 'localStorage', text: local }, { where: 'sessionStorage', text: session });
    };
    context.pages().forEach(watch);
    context.on('page', watch);
    await use({ secret: (value, kind) => secrets.set(value, kind), snapshot });
    for (const page of context.pages()) {
      if (page.isClosed() || !page.url().startsWith('http')) continue;
      await snapshot(page);
      seen.push({ where: 'the page URL', text: page.url() });
    }
    const leaks = new Set(seen.flatMap(({ where, text }) =>
      [...secrets].filter(([value]) => text.includes(value)).map(([, kind]) => `${kind} in ${where}`)));
    // Names the kind and the place only, so a failure never prints the secret itself.
    expect([...leaks], 'secrets the browser kept').toEqual([]);
  }, { auto: true }],
});
export { expect };

/** Runs a test against a gateway with the shipped EZVIZ and Hik-Connect sign-ins and a synthetic vendor. */
export const trialTest = test.extend<{ trial: TrialGateway }>({
  trial: async ({}, use) => {
    const { id, url } = await control<{ id: string; url: string }>('/gateways/trial');
    await use({
      url,
      vendor: () => control(`/gateways/${id}/vendor`, 'GET'),
      endSessions: async () => { await control(`/gateways/${id}/vendor/end-sessions`); },
    });
    await control(`/gateways/${id}`, 'DELETE');
  },
  baseURL: async ({ trial }, use) => use(trial.url),
});

/** Creates the first owner and, unless told otherwise, one site, then opens the app signed in. */
export async function signedIn(page: Page, { site = true } = {}) {
  const bootstrap = await page.request.post('/api/bootstrap', {
    data: { username: owner.username, display_name: owner.display, password: owner.password },
  });
  expect(bootstrap.ok(), 'first owner created').toBeTruthy();
  if (site) {
    const created = await page.request.post('/api/sites', { data: { name: siteName, timezone: 'Asia/Jakarta', latitude: null, longitude: null } });
    expect(created.ok(), 'site created').toBeTruthy();
  }
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Connect your first recorder or camera' })).toBeVisible();
}

export const wizard = (page: Page) => page.getByRole('dialog', { name: 'Add connection' });

/** Opens guided setup from the empty catalog with one of the five method cards. */
export async function startWith(page: Page, method: 'Connect an existing account' | 'Discover local devices' | 'Scan a QR code' | 'Connect by serial number' | 'Manual connection') {
  await page.getByRole('button', { name: new RegExp(`^${method}`) }).click();
  await expect(wizard(page)).toBeVisible();
  return wizard(page);
}

export async function chooseBrand(dialog: Locator, brand: string) {
  await dialog.locator('.brand-card', { hasText: brand }).click();
}

type DeviceSignIn = { http?: number | string; rtsp?: number | string; username?: string; password?: string };

/** Fills the single-device form with the lab recorder's details, each overridable. */
export async function fillRecorder(dialog: Locator, gateway: Gateway, given: DeviceSignIn & { name?: string; address?: string } = {}) {
  const sign = { http: gateway.recorderPort, rtsp: lab.recorder.rtsp_port, username: lab.recorder.username, password: lab.recorder.password, ...given };
  if (given.name !== undefined) await dialog.getByLabel('Name', { exact: true }).fill(given.name);
  if (given.address !== undefined) await dialog.getByLabel('IP address or hostname').fill(given.address);
  await openPorts(dialog);
  await dialog.getByLabel('Web port').fill(String(sign.http));
  await dialog.getByLabel('RTSP port').fill(String(sign.rtsp));
  await dialog.getByLabel('Device username').fill(sign.username);
  await dialog.getByLabel('Device password').fill(sign.password);
}

export async function openPorts(dialog: Locator) {
  const ports = dialog.locator('details.advanced-setup', { hasText: 'Ports and HTTPS' });
  if (!await ports.evaluate(element => (element as HTMLDetailsElement).open)) await ports.locator('summary').click();
}

/** A manual Hikvision connection to the lab recorder, tested and on the review step. */
export async function testRecorder(page: Page, gateway: Gateway, name = 'Lab NVR') {
  const dialog = await startWith(page, 'Manual connection');
  await fillRecorder(dialog, gateway, { name, address: lab.recorder.host });
  await dialog.getByRole('button', { name: 'Test connection' }).click();
  await expect(dialog.getByRole('heading', { name: 'Check and save' })).toBeVisible();
  await expect(dialog.getByText(`${lab.recorder.channels} channels found`)).toBeVisible();
  return dialog;
}

/** Shows the preview of the chosen channel and returns the decoded picture's size. */
export async function previewPicture(dialog: Locator, channel = 0) {
  const select = dialog.getByLabel('Channel', { exact: true });
  if (await select.count()) await select.selectOption({ index: channel });
  await dialog.getByRole('button', { name: 'Show preview' }).click();
  const picture = dialog.getByRole('img', { name: /^Preview of / });
  await expect(picture).toBeVisible();
  await expect(dialog.locator('.review-card .chip', { hasText: 'Picture verified' })).toBeVisible();
  return picture.evaluate(image => ({ width: (image as HTMLImageElement).naturalWidth, height: (image as HTMLImageElement).naturalHeight }));
}

/** Elements a phone user would have to scroll sideways to see. */
export async function sidewaysOverflow(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const width = document.documentElement.clientWidth;
    const name = (element: Element) => element.tagName.toLowerCase() + [...element.classList].map(item => '.' + item).join('');
    const found: string[] = [];
    if (document.documentElement.scrollWidth > width + 1) found.push(`page ${document.documentElement.scrollWidth}px wide in ${width}px`);
    for (const element of document.querySelectorAll('dialog[open], dialog[open] *, body *')) {
      const style = getComputedStyle(element);
      if (style.display === 'none' || style.visibility === 'hidden') continue;
      const box = element.getBoundingClientRect();
      if (element.tagName === 'DIALOG' && (box.left < -1 || box.right > width + 1)) found.push(`${name(element)} outside the viewport`);
      if (['auto', 'scroll'].includes(style.overflowX) && element.scrollWidth > element.clientWidth + 1) found.push(`${name(element)} scrolls sideways`);
    }
    return [...new Set(found)];
  });
}

/** Whether the page can play H.264 through Media Source Extensions, as the live view asks it. */
export async function playsH264(page: Page) {
  return page.evaluate(() => {
    const MSE = window.MediaSource ?? (window as unknown as { ManagedMediaSource?: typeof MediaSource }).ManagedMediaSource;
    return !!MSE && MSE.isTypeSupported('video/mp4; codecs="avc1.42e01e"');
  });
}

/** The focused live tile plays: the picture has a size and keeps changing. Returns the transport. */
export async function livePlays(page: Page) {
  const h264 = await playsH264(page);
  const tile = page.locator('.focus-video');
  await expect(tile.locator('.transport-badge')).toHaveText(h264 ? 'H.264' : 'MJPEG');
  await expect(tile.locator('.video-status')).toHaveText('Playing', { timeout: 30_000 });
  if (h264) {
    const video = tile.locator('video');
    await expect.poll(() => video.evaluate(element => (element as HTMLVideoElement).videoWidth)).toBeGreaterThan(0);
    const start = await video.evaluate(element => (element as HTMLVideoElement).currentTime);
    await expect.poll(() => video.evaluate(element => (element as HTMLVideoElement).currentTime), { timeout: 20_000 }).toBeGreaterThan(start + 2);
  } else {
    const image = tile.locator('img');
    await expect.poll(() => image.evaluate(element => (element as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);
    const first = await image.screenshot();
    await expect.poll(async () => (await image.screenshot()).equals(first), { timeout: 20_000, message: 'new frames keep arriving' }).toBe(false);
  }
  return h264 ? 'H.264 through Media Source Extensions' : 'MJPEG: the page reports no H.264 support';
}

export const mobile = (projectName: string) => /emulat(ion|or)$/.test(projectName);
