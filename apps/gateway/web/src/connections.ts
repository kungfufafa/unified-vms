// Guided device setup on the gateway: connection options, a test that returns a short-lived
// ticket, a preview of one channel and a save that consumes the ticket. Passwords go only
// into the test request; tickets live only in React state.
import { api, ApiError, brands, request, type Brand } from './api';
import type { LabelBrand } from './labelQr';

export type VendorBrand = LabelBrand;
export type ConnectionOption = { brand: VendorBrand; account: string; account_reason: string; local: string | null; p2p: string | null };
export type Found = { address: string; model: string | null; vendor: Brand | null; serial: string | null };
export type ConnectionInput = {
  site_id: string; name: string; brand: Brand; mode: 'local' | 'serial'; host: string;
  http_port?: number; rtsp_port?: number; https?: boolean;
  username?: string; password?: string; live_path?: string; sub_path?: string;
};
export type Tested = {
  ticket: string; duplicate: string | null; name: string | null; model: string | null;
  channels: { index: number; name: string }[]; rtsp: string; warnings: string[]; managementRefused: boolean;
};
export type Saved = { device: { id: string; name: string }; channels: { id: string; index: number; name?: string }[] };

export const accountNames: Record<VendorBrand, string> = { hikvision: 'Hik-Connect', dahua: 'DMSS', ezviz: 'EZVIZ', imou: 'Imou Life' };
const vendorBrands = Object.keys(accountNames) as VendorBrand[];
const isBrand = (value: unknown): value is Brand => typeof value === 'string' && Object.hasOwn(brands, value);
const text = (value: unknown) => typeof value === 'string' ? value : null;

/** Whether the gateway predates guided setup: an unknown API route answers exactly this. */
export function routeMissing(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404 && error.message === 'Not found.';
}

export function parseOptions(value: unknown): ConnectionOption[] {
  if (!Array.isArray(value)) throw new Error('The gateway sent connection options this app can’t read.');
  return value.flatMap(item => {
    const brand = item?.brand;
    if (!vendorBrands.includes(brand)) return [];
    return [{ brand, account: text(item.account) ?? 'unverified', account_reason: text(item.account_reason) ?? '', local: text(item.local), p2p: text(item.p2p) }];
  });
}

/** The gateway's connection options, or 'legacy' when it only has the classic device form. */
export async function loadOptions(signal?: AbortSignal): Promise<ConnectionOption[] | 'legacy'> {
  try { return parseOptions(await api<unknown>('/connections/options', { signal })); }
  catch (error) {
    if (routeMissing(error)) return 'legacy';
    throw error;
  }
}

/** P2P through the vendor's service, only when this gateway says it offers it. */
export function p2pFor(options: ConnectionOption[] | null, brand: Brand): string | null {
  return options?.find(option => option.brand === brand)?.p2p ?? null;
}

/** A local connection on the gateway's network: native for three brands, never for Imou. */
export function localFor(options: ConnectionOption[] | null, brand: Brand): string | null {
  if (brand === 'imou') return null;
  if (brand === 'onvif' || brand === 'generic_rtsp') return 'Local network';
  const option = options?.find(item => item.brand === brand);
  return option ? option.local : 'Local network';
}

export async function discover(signal?: AbortSignal): Promise<Found[]> {
  const list = await api<unknown>('/devices/discover', { method: 'POST', signal });
  if (!Array.isArray(list)) return [];
  return list.flatMap(item => typeof item?.address === 'string' && item.address
    ? [{ address: item.address, model: text(item.model), vendor: isBrand(item.vendor) ? item.vendor : null, serial: text(item.serial) }]
    : []);
}

/** A random v4 UUID. crypto.randomUUID needs a secure context, and a LAN gateway may serve plain HTTP. */
function attemptId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = bytes[6] & 0x0f | 0x40;
  bytes[8] = bytes[8] & 0x3f | 0x80;
  const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/**
 * The returned ticket is the caller's to release. Until the answer is read, the test is named
 * by its attempt, so a stop or a lost answer releases whatever the gateway goes on to finish.
 */
export async function testConnection(input: ConnectionInput, signal?: AbortSignal): Promise<Tested> {
  if (signal?.aborted) throw signal.reason ?? new DOMException('Aborted', 'AbortError');
  const attempt = attemptId();
  // Start the keepalive request during pagehide, before the browser can suspend this page.
  const stop = () => release({ attempt_id: attempt });
  signal?.addEventListener('abort', stop, { once: true });
  try {
    const result = await api<Record<string, unknown>>('/connections/test', { data: { ...input, attempt_id: attempt }, signal });
    if (typeof result?.ticket !== 'string' || !result.ticket) throw new Error('The gateway didn’t return a connection test.');
    const channels = Array.isArray(result.channels) ? result.channels.flatMap(channel => Number.isInteger(channel?.index)
      ? [{ index: channel.index as number, name: text(channel.name) || `Channel ${channel.index}` }] : []) : [];
    return {
      ticket: result.ticket, managementRefused: result.management_refused === true, duplicate: text(result.duplicate) ?? text(result.possible_duplicate),
      name: text(result.name), model: text(result.model), channels, rtsp: text(result.rtsp) ?? 'NotChecked',
      warnings: Array.isArray(result.warnings) ? result.warnings.filter((warning): warning is string => typeof warning === 'string') : [],
    };
  } catch (error) {
    if (!signal?.aborted && !(error instanceof ApiError)) stop();
    throw error;
  } finally {
    signal?.removeEventListener('abort', stop);
  }
}

/** One JPEG frame from one channel of a tested device. */
export async function previewChannel(ticket: string, index: number, signal?: AbortSignal): Promise<Blob> {
  const response = await request('/connections/preview', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ ticket, index }), signal,
  });
  if (!(response.headers.get('Content-Type') ?? '').toLowerCase().startsWith('image/jpeg')) throw new Error('The preview wasn’t a picture.');
  return response.blob();
}

export async function saveConnection(ticket: string, options: { signal?: AbortSignal; inventoryOnly?: boolean } = {}): Promise<Saved> {
  const data = options.inventoryOnly ? { ticket, inventory_only: true } : { ticket };
  const result = await api<Record<string, unknown>>('/connections/save', { data, signal: options.signal });
  const device = result?.device as { id?: unknown; name?: unknown } | undefined;
  const channels = Array.isArray(result?.channels) ? result.channels.flatMap(channel => typeof channel?.id === 'string' && Number.isInteger(channel.index)
    ? [{ id: channel.id as string, index: channel.index as number, name: text(channel.name) ?? undefined }] : []) : [];
  return { device: { id: text(device?.id) ?? '', name: text(device?.name) ?? '' }, channels };
}

/** Releases a ticket. Safe to call while the page unloads; failures don't matter. */
export function cancelTicket(ticket: string): void {
  release({ ticket });
}

function release(test: { ticket: string } | { attempt_id: string }): void {
  void request('/connections/cancel', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(test), keepalive: true,
  }, false).catch(() => undefined);
}

export type Failure = 'rejected' | 'locked' | 'unreachable' | 'certificate' | 'wrong-brand' | 'access' | 'invalid'
  | 'expired' | 'limit' | 'forbidden' | 'session' | 'missing' | 'offline' | 'other';

export function classify(error: unknown, ticketed = false): Failure {
  if (!(error instanceof ApiError)) return error instanceof TypeError ? 'offline' : 'other';
  const detail = error.message;
  switch (error.deviceProblem) {
    case 'credentials_rejected': return 'rejected';
    case 'locked': return 'locked';
    case 'access_denied': return 'access';
    case 'wrong_brand': return 'wrong-brand';
    case 'unreachable': case 'name_not_found': case 'refused': return 'unreachable';
    case 'device_busy': return 'limit';
  }
  if (error.certificate || /certificate/i.test(detail)) return 'certificate';
  if (error.status === 401) return 'session';
  if (error.status === 403 && !/may not use|operation denied/i.test(detail)) return 'forbidden';
  if (routeMissing(error)) return ticketed ? 'expired' : 'missing';
  if (/too many wrong passwords|locked|blocking this computer/i.test(detail)) return 'locked';
  if (/reject|refused the (username|password)|wrong (password|code)|authenticat/i.test(detail)) return 'rejected';
  if (ticketed && (error.status === 410 || /expired|ticket/i.test(detail))) return 'expired';
  if (error.status === 503 || error.status === 429 || /resource limit|too many/i.test(detail)) return 'limit';
  if (/another brand|wrong brand|answered like/i.test(detail)) return 'wrong-brand';
  if (/may not use|operation denied/i.test(detail)) return 'access';
  if (error.status === 504 || /unreachable|timed? ?out|no route|didn.t answer|did not answer|refused the connection|connection refused|resolve|network error|offline/i.test(detail)) return 'unreachable';
  if (error.status === 400) return 'invalid';
  return 'other';
}

/** Failures after which no device in a batch is sent the same credentials. */
export function stopsBatch(failure: Failure): boolean {
  return !['unreachable', 'certificate', 'wrong-brand', 'access', 'invalid'].includes(failure);
}

export const failureHints: Partial<Record<Failure, string>> = {
  rejected: 'Check the password before trying again: repeated attempts can lock the device.',
  locked: 'Wait until the device unlocks before trying again.',
  unreachable: 'Check that the device is on and on the gateway’s network.',
  certificate: 'This device’s HTTPS certificate needs your check. Use the advanced form to inspect and trust it.',
  'wrong-brand': 'The device answered like another brand. No password was sent. Choose its brand and try again.',
  expired: 'This check expired. Test the device again.',
  limit: 'The gateway is busy with other checks. Wait a moment, then retry.',
  missing: 'This gateway doesn’t offer guided setup. Use the classic form.',
  offline: 'Couldn’t reach the gateway. Check your connection, then retry.',
};

export type Outcome<R> = { ok: true; value: R } | { ok: false; error: unknown; failure: Failure };

/**
 * Runs `run` for each item in order, one at a time. Stops at the first failure that could
 * mean a rejected or locked credential, so the rest are never sent it.
 */
export async function runInOrder<T, R>(items: T[], run: (item: T) => Promise<R>, report: (index: number, outcome: Outcome<R>) => void,
  signal?: AbortSignal, stopAfter?: (result: R) => Failure | undefined): Promise<{ stoppedAt: number | null; failure?: Failure }> {
  for (let index = 0; index < items.length; index++) {
    if (signal?.aborted) return { stoppedAt: index };
    try {
      const value = await run(items[index]);
      report(index, { ok: true, value });
      const failure = stopAfter?.(value);
      if (failure) return { stoppedAt: index, failure };
    }
    catch (error) {
      if (signal?.aborted) return { stoppedAt: index };
      const failure = classify(error);
      report(index, { ok: false, error, failure });
      if (stopsBatch(failure)) return { stoppedAt: index, failure };
    }
  }
  return { stoppedAt: null };
}

export function probeRefusal(result: Tested): Failure | undefined {
  return result.managementRefused || result.rtsp === 'CredentialsRejected' ? 'rejected' : undefined;
}

export function canSave(result: Tested, frame: number | undefined, consent: boolean): boolean {
  return !result.duplicate && (consent || result.channels.some(channel => channel.index === frame));
}

/** What the gateway's check says about video. It never claims a picture: only a preview shows one. */
export function videoCheck(rtsp: string): { tone: 'ok' | 'warn' | 'neutral'; text: string } {
  switch (rtsp) {
    case 'Verified': return { tone: 'ok', text: 'Video sign-in accepted. Preview a channel to see a picture.' };
    case 'CredentialsRejected': return { tone: 'warn', text: 'The device accepted the password, but its video sign-in refused the camera it checked.' };
    case 'UnsupportedAuth': return { tone: 'warn', text: 'The video stream asks for a sign-in method live view can’t answer.' };
    case 'Unreachable': return { tone: 'warn', text: 'The video port didn’t answer. Check the RTSP port and that RTSP is on.' };
    default: return { tone: 'neutral', text: 'Video not checked yet. Preview a channel to see a picture.' };
  }
}

export function suggestName(brand: Brand, host: string, model?: string | null): string {
  const label = model?.trim() || brands[brand];
  const tail = /^\d{1,3}(\.\d{1,3}){3}$/.test(host) ? host.split('.').pop() : host;
  return `${label} ${tail}`.slice(0, 120);
}

export const sameHost = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

// Progress kept in this tab while someone checks a label or a vendor app on a phone. It
// holds no password, code, serial number or ticket.
export type Step = 'method' | 'accounts' | 'discover' | 'serial' | 'connect';
export type Method = 'account' | 'discover' | 'qr' | 'serial' | 'address' | 'other';
export type DraftTarget = { address: string; brand: Brand | null; name: string; model: string | null };
type Network = { http: string; rtsp: string; https: boolean };
export type CameraPicks = { account: string; cameras: string[] };
export type Draft = {
  user: string; savedAt: number; step: Step; method: Method; brand: Brand | null; siteId: string | null;
  targets: DraftTarget[]; network?: Network; picks?: CameraPicks; scrollTop?: number;
};

const DRAFT_KEY = 'uvms-connect-draft';
const DRAFT_TTL = 30 * 60 * 1000;
const steps: Step[] = ['method', 'accounts', 'discover', 'serial', 'connect'];
const methods: Method[] = ['account', 'discover', 'qr', 'serial', 'address', 'other'];
type StorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;
const session = (): StorageLike | null => { try { return window.sessionStorage; } catch { return null; } };
const local = (): StorageLike | null => { try { return window.localStorage; } catch { return null; } };
const short = (value: unknown, max: number) => typeof value === 'string' && value.length <= max ? value : null;
const isId = (id: unknown): id is string => typeof id === 'string' && /^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/.test(id);

// A catalog refresh must not start video behind the wizard. Only channel IDs
// are needed to keep new arrivals off the free wall across a tab reload.
const WALL_KEY = 'uvms-connect-off-wall';
export function readOffWall(user: string, storage = session()): Set<string> {
  try {
    const data = JSON.parse(storage?.getItem(WALL_KEY) ?? 'null');
    if (data?.user === user && Array.isArray(data.channels)) return new Set(data.channels.filter(isId));
  } catch { /* Private browsing can disable storage. */ }
  return new Set();
}
export function rememberOffWall(user: string, channels: ReadonlySet<string>, storage = session()): void {
  try {
    if (channels.size) storage?.setItem(WALL_KEY, JSON.stringify({ user, channels: [...channels].filter(isId) }));
    else storage?.removeItem(WALL_KEY);
  } catch { /* Apply the selection in memory. */ }
}

export function bareHost(host: string): boolean {
  if (/^[\p{L}\p{N}_.-]+$/u.test(host)) return true;
  const address = host.startsWith('[') && host.endsWith(']') ? host.slice(1, -1) : host;
  if (!address.includes(':') || !/^[a-f\d:.]+$/i.test(address)) return false;
  try {
    return new URL('http://[' + address + ']').hostname.startsWith('[');
  } catch { return false; }
}

const draftText = (field: unknown) => {
  const value = short(field, 120);
  return value && !/[:@/?#=&%\\\p{C}]/u.test(value) ? value : null;
};
const draftPort = (port: unknown) => typeof port === 'string' && /^\d{1,5}$/.test(port) ? port : '';

function cleanDraft(value: Draft): Draft {
  const { user, savedAt, step, method } = value;
  const local = (step === 'discover' || step === 'connect') && ['discover', 'address', 'other'].includes(method);
  const targets = local && Array.isArray(value.targets) ? value.targets.slice(0, 32).flatMap(target => {
    const address = short(target?.address, 253)?.trim();
    if (!address || !bareHost(address)) return [];
    return [{ address, name: draftText(target.name) ?? '', brand: isBrand(target.brand) ? target.brand : null, model: draftText(target.model) }];
  }) : [];
  const draft: Draft = { user, savedAt, step, method, brand: isBrand(value.brand) ? value.brand : null, siteId: short(value.siteId, 64), targets };
  if (step === 'connect' && targets.length === 1 && value.network) {
    const { http, rtsp, https } = value.network;
    draft.network = { http: draftPort(http), rtsp: draftPort(rtsp), https: https === true };
  }
  if (step === 'accounts' && method === 'account' && value.picks) {
    const { account, cameras } = value.picks;
    if (isId(account) && Array.isArray(cameras)) {
      const valid = cameras.slice(0, 4096).filter(id => typeof id === 'string' && /^[a-f\d]{64}$/.test(id));
      draft.picks = { account, cameras: [...new Set(valid)] };
    }
  }
  if (['accounts', 'discover', 'connect'].includes(step) && typeof value.scrollTop === 'number'
    && Number.isFinite(value.scrollTop) && value.scrollTop > 0) draft.scrollTop = Math.round(value.scrollTop);
  return draft;
}

export function saveDraft(draft: Draft, storage = session()): void {
  try { storage?.setItem(DRAFT_KEY, JSON.stringify(cleanDraft(draft))); } catch { clearDraft(storage); }
}

export function readDraft(user: string, now = Date.now(), storage = session()): Draft | null {
  try {
    const value = JSON.parse(storage?.getItem(DRAFT_KEY) ?? 'null');
    if (value?.user === user && typeof value.savedAt === 'number' && now >= value.savedAt && now - value.savedAt <= DRAFT_TTL
      && steps.includes(value.step) && methods.includes(value.method)) {
      const draft = cleanDraft(value);
      storage?.setItem(DRAFT_KEY, JSON.stringify(draft));
      return draft;
    }
  } catch { /* Unavailable or unreadable. */ }
  clearDraft(storage);
  return null;
}

export function clearDraft(storage = session()): void {
  try { storage?.removeItem(DRAFT_KEY); } catch { /* Nothing to clear. */ }
}

const SITE_KEY = 'uvms-last-site';
/** The site last saved to, if it's still one this person can use. */
export function lastSite(ids: string[], storage = local()): string | null {
  try {
    const id = storage?.getItem(SITE_KEY);
    return id && ids.includes(id) ? id : null;
  } catch { return null; }
}
export function rememberSite(id: string, storage = local()): void {
  try { storage?.setItem(SITE_KEY, id); } catch { /* Optional. */ }
}

const SETUP_KEY = 'uvms-device-setup';
/** Whether this browser uses the classic device form instead of guided setup. */
export function classicSetup(storage = local()): boolean {
  try { return storage?.getItem(SETUP_KEY) === 'classic'; } catch { return false; }
}
export function setClassicSetup(classic: boolean, storage = local()): void {
  try {
    if (classic) storage?.setItem(SETUP_KEY, 'classic');
    else storage?.removeItem(SETUP_KEY);
  } catch { /* Optional. */ }
}
