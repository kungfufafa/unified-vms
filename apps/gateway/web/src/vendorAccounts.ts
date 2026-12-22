// Existing vendor accounts linked on the gateway (Hik-Connect, DMSS, EZVIZ, Imou Life). Every
// call to /api/connections/accounts answers with the whole panel. A password or code goes only
// into the one request that needs it; nothing here is stored.
import { api, ApiError, request, type Brand } from './api';

export type AccountProvider = 'hik_connect' | 'dmss' | 'ezviz' | 'imou_life';
export const providerNames: Record<AccountProvider, string> = { hik_connect: 'Hik-Connect', dmss: 'DMSS', ezviz: 'EZVIZ', imou_life: 'Imou Life' };
const providers = Object.keys(providerNames) as AccountProvider[];

export type AccountId = string & { readonly __brand: 'VendorAccountId' };
export type LinkId = string & { readonly __brand: 'AccountLinkId' };
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const isAccountId = (value: unknown): value is AccountId => typeof value === 'string' && uuid.test(value);
const isLinkId = (value: unknown): value is LinkId => typeof value === 'string' && uuid.test(value);

export type RegionRule = { kind: 'detected' } | { kind: 'choose'; regions: string[] };
/** A vendor this gateway can sign in to and read the camera list of. Others are never listed. */
export type Offer = { provider: AccountProvider; regions: RegionRule; persistent_sessions: boolean; trial: boolean };
/** A sign-in no real account has proven yet, and whether an administrator turned it on here. */
export type Trial = { provider: AccountProvider; on: boolean };
export type AccountStatus = 'active' | 'needs_sign_in' | 'access_revoked';
export type AccountSummary = {
  id: AccountId; provider: AccountProvider; region: string; label: string; site_id: string; status: AccountStatus;
  linked_at: string; last_sync_at: string | null; cameras: number; imported: number;
};
/** What the vendor wants answered: a code it sent, or the characters in a picture (`null` when it can’t be shown). */
export type CodePrompt = { kind: 'sent'; to: string | null } | { kind: 'image'; url: string | null };
export type CodeChallenge = { link: LinkId; prompt: CodePrompt; wrong: boolean; expires_at: string };
/** Where a device test would connect: a local address, or a serial number for vendor P2P. */
export type Destination = { brand: Brand; mode: 'local' | 'serial'; host: string };
export type CameraChoice = {
  id: string; recorder_id: string; device_name: string; name: string; channel: number; ownership: 'own' | 'shared' | 'unknown';
  access: 'allowed' | 'needs_permission'; online: boolean | null; missing: boolean; importable: boolean; added: boolean;
  direct: Destination | null;
  /** Once imported, its video comes through the account. */
  relayed: boolean;
};
const outcomes = ['saved', 'already_added', 'needs_review', 'needs_permission', 'needs_camera_access', 'not_listed', 'failed'] as const;
export type OutcomeKind = typeof outcomes[number];
export type ImportResult = { id: string; outcome: OutcomeKind; channel: string | null };
export type AccountPanel = {
  offers: Offer[]; trials: Trial[]; accounts: AccountSummary[]; selected: AccountId | null; challenge: CodeChallenge | null;
  cameras: CameraChoice[]; results: ImportResult[]; sync_error: string | null;
};

export type AccountRequest =
  | { action: 'list' }
  | { action: 'begin'; provider: AccountProvider; site: string; region: string | null; username: string; password: string }
  | { action: 'verify'; link: LinkId; code: string }
  | { action: 'cancel'; link: LinkId }
  | { action: 'open' | 'sync' | 'unlink'; account: AccountId }
  | { action: 'trial'; provider: AccountProvider; enabled: boolean }
  | { action: 'import'; account: AccountId; site: string; cameras: string[]; save_without_video_check: true };

type Json = Record<string, unknown>;
const isObject = (value: unknown): value is Json => typeof value === 'object' && value !== null && !Array.isArray(value);
const text = (value: unknown) => typeof value === 'string' ? value : null;
const count = (value: unknown) => Number.isSafeInteger(value) && (value as number) >= 0 ? value as number : 0;
function oneOf<T extends string>(values: readonly T[], value: unknown): value is T {
  return (values as readonly unknown[]).includes(value);
}
const list = <T>(value: unknown, parse: (item: Json) => T | null): T[] =>
  Array.isArray(value) ? value.flatMap(item => { const parsed = isObject(item) ? parse(item) : null; return parsed ? [parsed] : []; }) : [];

const destinations: Record<string, Omit<Destination, 'host'>> = {
  hikvision: { brand: 'hikvision', mode: 'local' },
  dahua: { brand: 'dahua', mode: 'local' },
  dahua_easy4ip: { brand: 'dahua', mode: 'serial' },
  ezviz: { brand: 'ezviz', mode: 'local' },
  imou: { brand: 'imou', mode: 'serial' },
};

function parseOffer(item: Json): Offer | null {
  const availability = item.availability, regions = item.regions;
  if (!oneOf(providers, item.provider) || !isObject(availability) || !oneOf(['import_camera_list', 'trial'], availability.kind) || !isObject(regions)) return null;
  const rule: RegionRule | null = regions.kind === 'detected' ? { kind: 'detected' }
    : regions.kind === 'choose' && Array.isArray(regions.regions)
      ? { kind: 'choose', regions: regions.regions.filter((region): region is string => typeof region === 'string' && region !== '') } : null;
  if (!rule || (rule.kind === 'choose' && !rule.regions.length)) return null;
  return { provider: item.provider, regions: rule, persistent_sessions: item.persistent_sessions === true, trial: availability.kind === 'trial' };
}

function parseTrial(item: Json): Trial | null {
  const { provider, availability } = item;
  if (!oneOf(providers, provider) || !isObject(availability)) return null;
  if (availability.kind === 'trial') return { provider, on: true };
  return availability.kind === 'unavailable' && availability.reason === 'trial_off' ? { provider, on: false } : null;
}

function parseAccount(item: Json): AccountSummary | null {
  const { id, provider, region, label, site_id, status, linked_at } = item;
  if (!isAccountId(id) || !oneOf(providers, provider) || !oneOf(['active', 'needs_sign_in', 'access_revoked'], status)) return null;
  if (typeof region !== 'string' || typeof site_id !== 'string' || typeof linked_at !== 'string') return null;
  return {
    id, provider, region, label: text(label) || providerNames[provider], site_id, status, linked_at,
    last_sync_at: text(item.last_sync_at), cameras: count(item.cameras), imported: count(item.imported),
  };
}

function parseChallenge(item: unknown): CodeChallenge | null {
  if (!isObject(item) || !isLinkId(item.link) || typeof item.expires_at !== 'string' || Number.isNaN(Date.parse(item.expires_at))) return null;
  if (!isObject(item.prompt) || !oneOf(['sent', 'image'], item.prompt.kind)) return null;
  const url = text(item.prompt.url);
  const prompt: CodePrompt = item.prompt.kind === 'sent' ? { kind: 'sent', to: text(item.prompt.to) }
    : { kind: 'image', url: url && /^data:image\/(png|jpeg|gif);base64,[A-Za-z0-9+/]+=*$/.test(url) ? url : null };
  return { link: item.link, prompt, wrong: item.wrong === true, expires_at: item.expires_at };
}

function parseDestination(item: unknown): Destination | null {
  if (!isObject(item) || typeof item.vendor !== 'string' || !Object.hasOwn(destinations, item.vendor)) return null;
  const host = text(item.host)?.trim();
  return host ? { ...destinations[item.vendor], host } : null;
}

function parseCamera(item: Json): CameraChoice | null {
  const { id, device_name, name, channel } = item;
  if (typeof id !== 'string' || !id || !Number.isSafeInteger(channel)) return null;
  const device = text(device_name) || 'Device';
  return {
    id, recorder_id: text(item.recorder_id) || id, device_name: device, name: text(name) || `Channel ${channel}`, channel: channel as number,
    ownership: oneOf(['own', 'shared'], item.ownership) ? item.ownership : 'unknown',
    access: item.access === 'allowed' ? 'allowed' : 'needs_permission',
    online: typeof item.online === 'boolean' ? item.online : null,
    missing: item.missing === true, importable: item.importable === true, added: item.added === true,
    direct: parseDestination(item.direct), relayed: item.relayed === true,
  };
}

function parseResult(item: Json): ImportResult | null {
  const outcome = item.outcome;
  if (typeof item.id !== 'string' || !isObject(outcome) || !oneOf(outcomes, outcome.kind)) return null;
  return { id: item.id, outcome: outcome.kind, channel: text(outcome.channel) };
}

export function parsePanel(value: unknown): AccountPanel {
  if (!isObject(value) || !Array.isArray(value.capabilities) || !Array.isArray(value.accounts)) {
    throw new Error('The gateway sent an account panel this app can’t read.');
  }
  const accounts = list(value.accounts, parseAccount);
  const selected = accounts.find(account => account.id === value.selected)?.id ?? null;
  return {
    offers: list(value.capabilities, parseOffer), trials: list(value.capabilities, parseTrial), accounts, selected, challenge: parseChallenge(value.challenge),
    cameras: selected ? list(value.cameras, parseCamera) : [], results: list(value.results, parseResult),
    sync_error: text(value.sync_error) || null,
  };
}

export async function accountRequest(body: AccountRequest, signal?: AbortSignal): Promise<AccountPanel> {
  return parsePanel(await api<unknown>('/connections/accounts', { data: body, signal }));
}

/** Drops a sign-in that waits for its code. Safe while the page unloads; failures don't matter. */
export function cancelLink(link: LinkId): void {
  void request('/connections/accounts', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ action: 'cancel', link }), keepalive: true,
  }, false).catch(() => undefined);
}

/** Whether this gateway predates linked accounts: an unknown API route answers exactly this. */
export const routeMissing = (error: unknown) => error instanceof ApiError && error.status === 404 && error.message === 'Not found.';

/** Vendors whose accounts are watched through the account itself. */
export const relaysVideo = (provider: AccountProvider) => provider === 'hik_connect' || provider === 'ezviz';

/** Vendors with a sign-in on this gateway, used or not. */
export const covered = (panel: AccountPanel) =>
  [...new Set([...panel.offers, ...panel.trials].map(item => item.provider))];

/** True when there's nothing to show: no vendor to sign in to or try, no linked account and no code to enter. */
export const panelEmpty = (panel: AccountPanel) => !covered(panel).length && !panel.accounts.length && !panel.challenge;

/** Cameras "select all" may pick: ones the account may import that aren't in the catalog yet. */
export const selectable = (camera: CameraChoice) =>
  camera.importable && !camera.added && !camera.missing && camera.access === 'allowed';

export function matchingCameras(cameras: CameraChoice[], search: string) {
  const query = search.toLocaleLowerCase().trim();
  return !query ? cameras : cameras.filter(camera => camera.device_name.toLocaleLowerCase().includes(query)
    || camera.name.toLocaleLowerCase().includes(query) || String(camera.channel) === query);
}

/** The cameras still chosen after `next` replaced a snapshot that showed account `shown`. */
export function carrySelection(chosen: ReadonlySet<string>, shown: AccountId | null, next: AccountPanel): Set<string> {
  if (next.selected !== shown) return new Set();
  return new Set(next.cameras.filter(camera => chosen.has(camera.id) && selectable(camera)).map(camera => camera.id));
}

/** Cameras by recorder or camera, in the order the account lists them. */
export function byDevice(cameras: CameraChoice[]) {
  const groups = new Map<string, CameraChoice[]>();
  for (const camera of cameras) {
    const key = camera.recorder_id || camera.id;
    const group = groups.get(key);
    if (group) group.push(camera);
    else groups.set(key, [camera]);
  }
  return [...groups].map(([key, items]) => ({ key, device: items[0].device_name, cameras: items }));
}

export function tally(results: ImportResult[]): Record<OutcomeKind, number> {
  const counts = Object.fromEntries(outcomes.map(kind => [kind, 0])) as Record<OutcomeKind, number>;
  for (const result of results) counts[result.outcome]++;
  return counts;
}

/** Cameras worth importing again: failed saves, and ones waiting for the owner's permission. */
export const retryable = (results: ImportResult[]) =>
  results.filter(result => result.outcome === 'failed' || result.outcome === 'needs_permission').map(result => result.id);

export const savedChannels = (results: ImportResult[]) =>
  results.flatMap(result => result.outcome === 'saved' && result.channel ? [result.channel] : []);

export function secondsLeft(expiresAt: string, now: number): number {
  return Math.max(0, Math.ceil((Date.parse(expiresAt) - now) / 1000));
}

export const clock = (seconds: number) => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;

export function syncedText(at: string | null, now: number): string {
  if (!at) return 'Not synced yet';
  const minutes = Math.floor((now - Date.parse(at)) / 60000);
  if (minutes < 1) return 'Synced just now';
  if (minutes < 60) return `Synced ${minutes} min ago`;
  if (minutes < 24 * 60) return `Synced ${Math.floor(minutes / 60)} h ago`;
  return `Synced ${new Date(at).toLocaleDateString()}`;
}

/** A serial number as it may be shown: only its last four characters. */
export const maskSerial = (serial: string) => `•••${serial.slice(-4)}`;

/** A device test the person confirmed, in the shape of the gateway's connection test. */
export type DirectTest = { site_id: string; name: string; brand: Brand; mode: 'local' | 'serial'; host: string; username?: string; password: string };

export function directTest(site: string, camera: { device_name: string; direct: Destination }, credentials: { username?: string; password: string }): DirectTest {
  return { site_id: site, name: camera.device_name, ...camera.direct, ...credentials };
}

/** Hikvision and Dahua devices sign in with a username; EZVIZ and Imou take only a code or password. */
export const needsUsername = (brand: Brand) => brand === 'hikvision' || brand === 'dahua';

export const devicePasswordLabel: Partial<Record<Brand, string>> = {
  ezviz: 'Device verification code (on the label)',
  imou: 'Safety code or device password',
};
