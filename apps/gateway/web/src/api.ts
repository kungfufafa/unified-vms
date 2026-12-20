export const brands = {
  dahua: 'Dahua',
  imou: 'Imou',
  hikvision: 'Hikvision',
  ezviz: 'EZVIZ',
  generic_rtsp: 'RTSP',
} as const;

export type Brand = keyof typeof brands;
export type Quality = 'sub' | 'main';
export type User = { display_name: string; role?: string };
export type Health = { authenticated: boolean; needs_bootstrap: boolean; user: User | null; version?: string };
export type Site = { id: string; name: string; timezone: string };
export type Device = { id: string; name: string; site_id: string; brand: Brand; host: string; mode: 'local' | 'serial' };
export type Channel = {
  id: string;
  name: string;
  enabled: boolean;
  device_id: string;
  device_name: string;
  site_id: string;
  site_name: string | null;
  brand: Brand;
  capabilities: {
    live: boolean;
    snapshot: boolean;
    ptz: boolean;
    recordings: boolean;
    export: boolean;
    alarms_supported: boolean;
    talk_supported: boolean;
  };
};

export class ApiError extends Error {
  constructor(public status: number, message: string) {
    super(message);
  }
}

let onExpired: (() => void) | undefined;
export function onSessionExpired(callback: () => void) {
  onExpired = callback;
  return () => { if (onExpired === callback) onExpired = undefined; };
}

export async function request(path: string, options: RequestInit = {}, auth = true) {
  const response = await fetch('/api' + path, { cache: 'no-store', credentials: 'same-origin', ...options });
  if (!response.ok) {
    if (response.status === 401 && auth && !options.signal?.aborted) onExpired?.();
    const detail = await response.json().catch(() => null);
    throw new ApiError(response.status, detail?.error || `Request failed (${response.status}).`);
  }
  return response;
}

export async function api<T>(path: string, options: RequestInit & { data?: unknown; auth?: boolean } = {}): Promise<T> {
  const { data, auth, ...init } = options;
  const response = await request(path, data === undefined ? init : {
    ...init,
    method: init.method ?? 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(data),
  }, auth);
  return response.status === 204 ? undefined as T : response.json();
}

export function cameraPath(id: string, operation: string, quality?: Quality) {
  return `/channels/${encodeURIComponent(id)}/${operation}${quality ? `?quality=${quality}` : ''}`;
}

export function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function downloadPath(url: string) {
  return /^\/api\/exports\/[a-zA-Z0-9_.-]+\.mp4$/.test(url) ? url : undefined;
}
