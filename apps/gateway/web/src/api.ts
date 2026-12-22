import { traceApiRequest } from './telemetry';

export const brands = {
  dahua: 'Dahua',
  imou: 'Imou',
  hikvision: 'Hikvision',
  ezviz: 'EZVIZ',
  generic_rtsp: 'RTSP',
  onvif: 'ONVIF',
} as const;

export type Brand = keyof typeof brands;
export type Quality = 'sub' | 'main';
export type Role = 'system_owner' | 'administrator' | 'supervisor' | 'operator';
export type ActionName = 'view_live' | 'view_recording' | 'snapshot' | 'export' | 'ptz' | 'manage_device' | 'manage_users' | 'view_audit';
export type User = { id: string; username: string; display_name: string; role: Role; disabled?: boolean };
export type Grant = {
  user_id: string;
  scope: { kind: 'site' | 'channel'; id: string } | { kind: 'global' };
  action: ActionName;
};
export type UserRecord = User & { disabled: boolean; created_at: string; grants: Grant[] };
export type Permissions = {
  manage_devices: boolean; manage_users: boolean; view_audit: boolean;
  manage_shared_layouts: boolean; import_setup: boolean; discover_devices: boolean;
  export_diagnostics: boolean;
};
export type AuthResult = { user: User; permissions: Permissions };
export type Health = { authenticated: boolean; needs_bootstrap: boolean; user: User | null; permissions?: Permissions; version?: string };
export type Site = { id: string; name: string; timezone: string; latitude: number | null; longitude: number | null };
export type Device = {
  id: string; name: string; site_id: string; brand: Brand; host: string; mode: 'local' | 'serial' | 'account';
  http_port?: number; rtsp_port?: number; https?: boolean;
  live_path?: string | null; sub_path?: string | null;
};
export type Channel = {
  id: string;
  name: string;
  enabled: boolean;
  device_id: string;
  device_name: string;
  site_id: string;
  site_name: string | null;
  live_status: 'online' | 'offline' | 'unknown';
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

export type Certificate = { fingerprint?: string; trusted: boolean; reason?: string };
export type CertificatePin = { host: string; port: number; fingerprint: string };
export class ApiError extends Error {
  constructor(public status: number, message: string, public certificate?: { expected?: string; presented: string }, public deviceProblem?: string) {
    super(message);
  }
}

let onExpired: (() => void) | undefined;
export function onSessionExpired(callback: () => void) {
  onExpired = callback;
  return () => { if (onExpired === callback) onExpired = undefined; };
}

export async function request(path: string, options: RequestInit = {}, auth = true) {
  const response = await traceApiRequest(() => fetch('/api' + path, { cache: 'no-store', credentials: 'same-origin', ...options }));
  if (!response.ok) {
    if (response.status === 401 && auth && !options.signal?.aborted) onExpired?.();
    const detail = await response.json().catch(() => null);
    throw new ApiError(response.status, detail?.error || `Request failed (${response.status}).`, detail?.certificate, detail?.device_problem?.kind);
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
