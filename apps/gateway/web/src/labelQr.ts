// The device serial number in a label QR, read as apps/desktop/src/label_qr.rs reads it.
// Other fields in the QR, including verification codes, never leave this module. The one
// exception is an Imou camera's safety code: it is the password the camera is reached with.

export type LabelBrand = 'hikvision' | 'ezviz' | 'dahua' | 'imou';
export const labelBrands: readonly LabelBrand[] = ['hikvision', 'dahua', 'ezviz', 'imou'];

/** What a label gave: the serial and, for Imou only, the safety code of the same QR. */
export type Label = { serial: string; code?: string };
export type LabelOutcome =
  | { kind: 'found'; label: Label }
  | { kind: 'none' }
  | { kind: 'multiple' }
  /** The QR holds another brand's serial: its label for each brand it fits. */
  | { kind: 'other-brand'; matches: { brand: LabelBrand; label: Label }[] };

export const labelMessages = {
  none: 'No device serial number found. Choose a clearer photo of the device QR or enter the SN manually.',
  multiple: 'More than one serial number found. Crop the photo to one device label.',
  unreadable: 'Couldn’t read the photo. Try a JPEG, PNG or WebP image.',
  tooLarge: 'This photo is too large. Crop it to the device label and try again.',
} as const;

type Found = Map<string, string | undefined>;
const alphanumeric = (text: string) => /^[A-Za-z0-9]*$/.test(text);

/** Rules of vms_domain::validate_device_serial: 1–50 letters, digits or hyphens. */
export function validSerial(serial: string): boolean {
  return /^[A-Za-z0-9-]{1,50}$/.test(serial);
}

function serialKey(key: string): boolean {
  return ['sn', 's/n', 'serial', 'serialnumber', 'deviceserial', 'devicesn'].includes(key.toLowerCase());
}

const hosts: Record<LabelBrand, string[]> = {
  hikvision: ['hik-connect.com', 'hikvision.com', 'ys7.com'],
  ezviz: ['ezvizlife.com', 'ezviz.com', 'ys7.com'],
  dahua: ['easy4ip.com', 'imoulife.com', 'lechange.com'],
  imou: ['easy4ip.com', 'imoulife.com', 'lechange.com'],
};
const usesP2p = (brand: LabelBrand) => brand === 'dahua' || brand === 'imou';

/** The JSON inside a DMSS device card ("Share device" › QR), at most 64 KiB of it. */
async function dmssCard(text: string): Promise<{ json: unknown } | undefined> {
  if (!text.startsWith('H4sI') || text.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(text)) return undefined;
  try {
    const packed = Uint8Array.from(atob(text), char => char.charCodeAt(0));
    const reader = new Blob([packed]).stream().pipeThrough(new DecompressionStream('gzip')).getReader();
    const chunks: Uint8Array[] = [];
    let size = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > 64 * 1024) { void reader.cancel(); return undefined; }
      chunks.push(value);
    }
    const json = new Uint8Array(size);
    let offset = 0;
    for (const chunk of chunks) { json.set(chunk, offset); offset += chunk.length; }
    return { json: JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(json)) };
  } catch { return undefined; }
}

/** Adds the serials `payload` holds for `brand` to `found`. */
export async function readPayload(payload: string, brand: LabelBrand, found: Found): Promise<void> {
  const text = payload.trim();
  const addWith = (value: string, code?: string) => {
    const serial = value.trim();
    if (!validSerial(serial)) return;
    const key = serial.toUpperCase();
    if (code !== undefined) found.set(key, code);
    else if (!found.has(key)) found.set(key, undefined);
  };
  if (usesP2p(brand)) {
    const card = await dmssCard(text);
    if (card) {
      for (const device of Array.isArray(card.json) ? card.json : [card.json]) {
        const serial = (device as { ip?: unknown } | null)?.ip;
        if (typeof serial === 'string' && serial.length >= 8 && serial.length <= 32 && alphanumeric(serial) && /[A-Za-z]/.test(serial)) addWith(serial);
      }
      return;
    }
  }

  // The bare QR on the recorder's P2P screen. A short verification code or a hyphenated
  // camera model on the same label is not a bare serial.
  if (alphanumeric(text) && /[0-9]/.test(text)
    && ((brand === 'hikvision' || brand === 'ezviz') ? text.length === 9 : text.length >= 8 && text.length <= 32)) {
    addWith(text);
    return;
  }

  const words = text.split(/[\t\n\f\r ]+/).filter(Boolean);
  const header = (words[0] ?? '').replace(/\/+$/, '');
  const address = header.startsWith('https://') ? header.slice(8) : header.startsWith('http://') ? header.slice(7) : header;
  const host = address.split(/[/?#]/)[0].toLowerCase();
  if (hosts[brand].some(name => host === name || (host.endsWith(name) && host.slice(0, -name.length).endsWith('.')))) {
    const query = address.indexOf('?');
    if (query >= 0) {
      for (const pair of address.slice(query + 1).split('#')[0].split('&')) {
        const split = pair.indexOf('=');
        if (split >= 0 && serialKey(pair.slice(0, split))) addWith(pair.slice(split + 1));
      }
    } else if (address.toLowerCase() === host && words[1] !== undefined) {
      // Hikvision and EZVIZ label layout: service domain, SN, then optional verification
      // code and model on separate lines.
      addWith(words[1]);
    }
    return;
  }

  // Dahua stickers can use unquoted keys and values: {SN:...,DT:...,SC:...}. Only
  // explicitly named serial fields are considered.
  const body = text.startsWith('{') && text.endsWith('}') && text.length >= 2 ? text.slice(1, -1) : text;
  const fields = body.split(/[,;\n\r]/).flatMap(field => {
    const split = field.search(/[:=]/);
    if (split < 0) return [];
    const unquote = (value: string) => value.trim().replace(/^"+|"+$/g, '');
    return [[unquote(field.slice(0, split)), unquote(field.slice(split + 1))] as const];
  });
  // An Imou camera's safety code ("SC") is its password.
  const safety = brand === 'imou' ? fields.find(([key]) => key.toLowerCase() === 'sc')?.[1] : undefined;
  const code = safety !== undefined && safety.length >= 4 && safety.length <= 32 && alphanumeric(safety) ? safety : undefined;
  for (const [key, value] of fields) if (serialKey(key)) addWith(value, code);
}

/** The one serial the QR codes of a label photo hold for `brand`. */
export async function readLabel(payloads: string[], brand: LabelBrand): Promise<LabelOutcome> {
  const read = async (target: LabelBrand) => {
    const found: Found = new Map();
    for (const payload of payloads) await readPayload(payload, target, found);
    return found;
  };
  const found = await read(brand);
  if (found.size > 1) return { kind: 'multiple' };
  const only = (map: Found): Label => {
    const [serial, code] = [...map][0];
    return code === undefined ? { serial } : { serial, code };
  };
  if (found.size === 1 && payloads.length === 1) return { kind: 'found', label: only(found) };
  const serials = new Set(found.keys());
  const matches: { brand: LabelBrand; label: Label }[] = [];
  for (const other of labelBrands) {
    if (other === brand) continue;
    const elsewhere = await read(other);
    for (const serial of elsewhere.keys()) serials.add(serial);
    if (serials.size > 1) return { kind: 'multiple' };
    if (!found.size && elsewhere.size) matches.push({ brand: other, label: only(elsewhere) });
  }
  if (found.size) return { kind: 'found', label: only(found) };
  return matches.length ? { kind: 'other-brand', matches } : { kind: 'none' };
}

/** A serial for display: only its last four characters. */
export function maskSerial(serial: string): string {
  const visible = serial.length > 6 ? serial.slice(-4) : '';
  return '•'.repeat(Math.min(Math.max(serial.length - visible.length, 4), 10)) + visible;
}

/** Same serial: exact match ignoring case and surrounding space, never a part of one. */
export function sameSerial(a: string | null | undefined, b: string | null | undefined): boolean {
  const left = a?.trim().toUpperCase(), right = b?.trim().toUpperCase();
  return !!left && left === right;
}

export function matchesLabel(device: { vendor: string | null; serial: string | null }, brand: string | null, label: Label | null): boolean {
  return !!label && !!brand && (device.vendor === null || device.vendor === brand) && sameSerial(device.serial, label.serial);
}
